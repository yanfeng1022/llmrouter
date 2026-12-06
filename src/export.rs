//! 会话导出：Markdown / Word(docx) / PDF。
//! ZIP(docx) 自行手写（仅标准库），PDF 借助系统浏览器 headless 打印 HTML。

use std::{fs, path::Path, process::Command, thread, time::Duration};

pub struct Image {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

pub struct Message {
    pub role: String,
    pub model: String,
    pub at: String,
    pub text: String,
    pub images: Vec<Image>,
}

pub struct Session {
    pub title: String,
    pub model: String,
    pub created_at: String,
    pub messages: Vec<Message>,
}

impl Message {
    pub fn is_user(&self) -> bool {
        self.role == "user"
    }
}

fn ext_for(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "jpg",
    }
}

// ---------------------------------------------------------------- Markdown

/// 用自定义图片目标生成 Markdown，image_target 收到图片序号与图片。
pub fn session_markdown_with<F: Fn(usize, &Image) -> String>(session: &Session, image_target: F) -> String {
    let mut out = format!("# {}\n\n", session.title.trim());
    out.push_str(&format!("- 模型：{}\n", session.model.trim()));
    out.push_str(&format!("- 创建：{}\n", session.created_at.trim()));
    out.push_str("\n---\n");
    let mut index = 0usize;
    for message in &session.messages {
        index += 1;
        let who = if message.is_user() { "你" } else { "助手" };
        let mut heading = format!("## {index} · {who}");
        if !message.model.trim().is_empty() {
            heading.push_str(&format!(" · {}", message.model.trim()));
        }
        if !message.at.trim().is_empty() {
            heading.push_str(&format!("　`{}`", message.at.trim()));
        }
        out.push_str(&format!("\n{}\n\n", heading));
        let text = message.text.trim();
        if !text.is_empty() {
            out.push_str(text);
            out.push('\n');
        }
        for (slot, image) in message.images.iter().enumerate() {
            out.push_str(&format!("\n![{}]({})\n", image.name, image_target(slot, image)));
        }
    }
    out
}

pub fn write_markdown(session: &Session, path: &Path) -> Result<(), String> {
    let media_name = format!(
        "{}_media",
        path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "session".into())
    );
    let media_dir = path.parent().unwrap_or_else(|| Path::new(".")).join(&media_name);
    // 收集所有图片，按出现顺序分配去重后的文件名。
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    for message in &session.messages {
        for image in &message.images {
            let mut name = sanitize_file_name(&image.name);
            if name.is_empty() {
                name = "image".into();
            }
            if !name.contains('.') {
                name.push('.');
                name.push_str(ext_for(&image.mime));
            }
            let stem = path_stem(&name);
            let mut candidate = name.clone();
            let mut counter = 1;
            while used.contains(&candidate) {
                candidate = format!("{stem}_{counter}.{}", ext_for(&image.mime));
                counter += 1;
            }
            used.push(candidate.clone());
            files.push((candidate, image.data.clone()));
        }
    }
    let cursor = std::cell::Cell::new(0usize);
    let text = session_markdown_with(session, |_, _| {
        let target = files
            .get(cursor.get())
            .map(|(name, _)| format!("{media_name}/{name}"))
            .unwrap_or_default();
        cursor.set(cursor.get() + 1);
        target
    });
    if !files.is_empty() {
        fs::create_dir_all(&media_dir).map_err(|error| format!("无法创建图片目录：{error}"))?;
        for (name, data) in &files {
            fs::write(media_dir.join(name), data).map_err(|error| format!("无法写入图片 {name}：{error}"))?;
        }
    }
    fs::write(path, text).map_err(|error| format!("无法写入文件：{error}"))
}

fn path_stem(name: &str) -> String {
    match name.rfind('.') {
        Some(index) => name[..index].to_string(),
        None => name.to_string(),
    }
}

fn sanitize_file_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|' { '_' } else { c })
        .collect()
}

// ---------------------------------------------------------------- Markdown 解析

#[derive(Clone, Debug)]
enum Inline {
    Text(String),
    Strong(Vec<Inline>),
    Emphasis(Vec<Inline>),
    Code(String),
    Link(String, Vec<Inline>),
    Image(String, String),
}

enum Frame {
    Strong,
    Emphasis,
    Link(String),
}

#[derive(Clone, Debug)]
enum Block {
    Heading(u8, Vec<Inline>),
    Paragraph(Vec<Inline>),
    Code(String),
    List(bool, Vec<Vec<Inline>>),
    Quote(Vec<Inline>),
    Rule,
}

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn parse_markdown(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    // 缓冲区栈：栈顶为当前累积目标，Strong/Emphasis/Link 入栈收集内联内容。
    let mut stack: Vec<Vec<Inline>> = vec![Vec::new()];
    let mut frames: Vec<Frame> = Vec::new();
    let mut lists: Vec<(bool, Vec<Vec<Inline>>)> = Vec::new();
    let mut quote_depth = 0usize;
    let mut heading: Option<u8> = None;
    let mut code = String::new();
    let mut in_code = false;

    for event in Parser::new(text) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => stack.last_mut().expect("stack").clear(),
                Tag::Heading { level, .. } => {
                    heading = Some(heading_level(level));
                    stack.last_mut().expect("stack").clear();
                }
                Tag::CodeBlock(_) => {
                    in_code = true;
                    code.clear();
                }
                Tag::BlockQuote => quote_depth += 1,
                Tag::List(start) => lists.push((start.is_some(), Vec::new())),
                Tag::Item => stack.last_mut().expect("stack").clear(),
                Tag::Strong => {
                    frames.push(Frame::Strong);
                    stack.push(Vec::new());
                }
                Tag::Emphasis => {
                    frames.push(Frame::Emphasis);
                    stack.push(Vec::new());
                }
                Tag::Link { dest_url, .. } => {
                    frames.push(Frame::Link(dest_url.to_string()));
                    stack.push(Vec::new());
                }
                Tag::Image { dest_url, title, .. } => stack.last_mut().expect("stack").push(Inline::Image(dest_url.to_string(), title.to_string())),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    let inline = std::mem::take(stack.last_mut().expect("stack"));
                    if quote_depth > 0 {
                        blocks.push(Block::Quote(inline));
                    } else {
                        blocks.push(Block::Paragraph(inline));
                    }
                }
                TagEnd::Heading(_) => {
                    let inline = std::mem::take(stack.last_mut().expect("stack"));
                    if let Some(level) = heading.take() {
                        blocks.push(Block::Heading(level, inline));
                    }
                }
                TagEnd::CodeBlock => {
                    in_code = false;
                    blocks.push(Block::Code(std::mem::take(&mut code)));
                }
                TagEnd::BlockQuote => quote_depth = quote_depth.saturating_sub(1),
                TagEnd::Item => {
                    let inline = std::mem::take(stack.last_mut().expect("stack"));
                    if let Some(list) = lists.last_mut() {
                        list.1.push(inline);
                    }
                }
                TagEnd::List(_) => {
                    if let Some((ordered, items)) = lists.pop() {
                        blocks.push(Block::List(ordered, items));
                    }
                }
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Link => {
                    let inner = stack.pop().unwrap_or_default();
                    let inline = match frames.pop() {
                        Some(Frame::Strong) => Inline::Strong(inner),
                        Some(Frame::Emphasis) => Inline::Emphasis(inner),
                        Some(Frame::Link(url)) => Inline::Link(url, inner),
                        None => Inline::Text(String::new()),
                    };
                    stack.last_mut().expect("stack").push(inline);
                }
                _ => {}
            },
            Event::Text(text) => {
                if in_code {
                    code.push_str(&text);
                } else {
                    stack.last_mut().expect("stack").push(Inline::Text(text.to_string()));
                }
            }
            Event::Code(text) => stack.last_mut().expect("stack").push(Inline::Code(text.to_string())),
            Event::SoftBreak | Event::HardBreak => stack.last_mut().expect("stack").push(Inline::Text(" ".into())),
            Event::Rule => blocks.push(Block::Rule),
            Event::TaskListMarker(done) => stack.last_mut().expect("stack").push(Inline::Text(if done { "[x] " } else { "[ ] " }.into())),
            Event::Html(_) | Event::InlineHtml(_) | Event::FootnoteReference(_) => {}
        }
    }
    let trailing = std::mem::take(stack.last_mut().expect("stack"));
    if !trailing.is_empty() {
        blocks.push(Block::Paragraph(trailing));
    }
    blocks
}

// ---------------------------------------------------------------- HTML

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn html_inline(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(text) => out.push_str(&escape_html(text)),
            Inline::Strong(inner) => out.push_str(&format!("<strong>{}</strong>", html_inline(inner))),
            Inline::Emphasis(inner) => out.push_str(&format!("<em>{}</em>", html_inline(inner))),
            Inline::Code(text) => out.push_str(&format!("<code>{}</code>", escape_html(text))),
            Inline::Link(url, inner) => out.push_str(&format!("<a href=\"{}\">{}</a>", escape_html(url), html_inline(inner))),
            Inline::Image(url, alt) => out.push_str(&format!("<img src=\"{}\" alt=\"{}\">", escape_html(url), escape_html(alt))),
        }
    }
    out
}

fn html_blocks(blocks: &[Block]) -> String {
    let mut out = String::new();
    for block in blocks {
        match block {
            Block::Heading(level, inlines) => out.push_str(&format!("<h{level}>{}</h{level}>\n", html_inline(inlines))),
            Block::Paragraph(inlines) => out.push_str(&format!("<p>{}</p>\n", html_inline(inlines))),
            Block::Code(code) => out.push_str(&format!("<pre><code>{}</code></pre>\n", escape_html(code))),
            Block::List(ordered, items) => {
                let tag = if *ordered { "ol" } else { "ul" };
                out.push_str(&format!("<{tag}>"));
                for item in items {
                    out.push_str(&format!("<li>{}</li>", html_inline(item)));
                }
                out.push_str(&format!("</{tag}>\n"));
            }
            Block::Quote(inlines) => out.push_str(&format!("<blockquote>{}</blockquote>\n", html_inline(inlines))),
            Block::Rule => out.push_str("<hr>\n"),
        }
    }
    out
}

pub fn html_document(session: &Session) -> String {
    let mut body = String::new();
    body.push_str(&format!("<h1>{}</h1>\n", escape_html(session.title.trim())));
    body.push_str(&format!(
        "<p class=\"meta\">模型：{} · 创建：{}</p>\n<hr>\n",
        escape_html(session.model.trim()),
        escape_html(session.created_at.trim())
    ));
    let mut index = 0usize;
    for message in &session.messages {
        index += 1;
        let who = if message.is_user() { "你" } else { "助手" };
        let class = if message.is_user() { "user" } else { "assistant" };
        body.push_str(&format!("<section class=\"msg {class}\">\n<h2>{index} · {who}"));
        if !message.model.trim().is_empty() {
            body.push_str(&format!(" · {}", escape_html(message.model.trim())));
        }
        body.push_str(&format!(" <span class=\"time\">{}</span></h2>\n", escape_html(message.at.trim())));
        let blocks = parse_markdown(&message.text);
        if blocks.is_empty() {
            body.push_str("<p class=\"meta\">（无文本内容）</p>\n");
        } else {
            body.push_str(&html_blocks(&blocks));
        }
        for image in &message.images {
            body.push_str(&format!(
                "<p><img src=\"data:{};base64,{}\"></p>\n",
                image.mime,
                base64_encode(&image.data)
            ));
        }
        body.push_str("</section>\n");
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{}</title><style>\
body{{font-family:\"Microsoft YaHei\",\"Segoe UI\",sans-serif;font-size:11pt;line-height:1.7;color:#1c2430;margin:0;}}\
h1{{font-size:20pt;margin:0 0 4px;}}h2{{font-size:12.5pt;margin:0 0 8px;border-bottom:1px solid #d7dde6;padding-bottom:4px;}}\
.meta{{color:#6b7684;font-size:9pt;}}\
section.msg{{margin:0 0 20px;page-break-inside:avoid;}}\
section.user h2{{color:#1d5fc4;}}section.assistant h2{{color:#1c7a56;}}\
pre{{background:#f4f6f9;padding:8px 10px;border-radius:5px;white-space:pre-wrap;word-break:break-word;font-family:Consolas,monospace;font-size:9.5pt;}}\
code{{background:#f0f2f5;padding:1px 4px;border-radius:3px;font-family:Consolas,monospace;font-size:9.5pt;}}\
blockquote{{margin:8px 0;padding-left:10px;border-left:3px solid #ccd3dd;color:#48525f;}}\
img{{max-width:100%;border-radius:5px;}}\
hr{{border:none;border-top:1px solid #d7dde6;}}\
@page{{size:A4;margin:16mm;}}</style></head><body>{}</body></html>",
        escape_html(session.title.trim()),
        body
    )
}

// ---------------------------------------------------------------- Word

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

struct DocxImage {
    name: String,
    ext: String,
    data: Vec<u8>,
    width: u32,
    height: u32,
}

fn docx_runs(inlines: &[Inline]) -> String {
    docx_runs_typed(inlines, false, false)
}

/// bold/italic 逐 run 施加，避免嵌套 <w:r>（Word 不允许）。
fn docx_runs_typed(inlines: &[Inline], bold: bool, italic: bool) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(text) => {
                if !text.is_empty() {
                    out.push_str(&format!("<w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r>", docx_rpr(bold, italic), escape_xml(text)));
                }
            }
            Inline::Strong(inner) => out.push_str(&docx_runs_typed(inner, true, italic)),
            Inline::Emphasis(inner) => out.push_str(&docx_runs_typed(inner, bold, true)),
            Inline::Code(text) => out.push_str(&format!(
                "<w:r><w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:eastAsia=\"Microsoft YaHei\"/><w:sz w:val=\"18\"/>{}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                docx_rpr(bold, italic),
                escape_xml(text)
            )),
            Inline::Link(url, inner) => out.push_str(&format!(
                "<w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r><w:r><w:t xml:space=\"preserve\"> ({})</w:t></w:r>",
                docx_rpr(bold, italic),
                docx_runs_typed(inner, bold, italic),
                escape_xml(url)
            )),
            Inline::Image(_, alt) => out.push_str(&format!("<w:r>{}<w:t xml:space=\"preserve\">[图片 {}]</w:t></w:r>", docx_rpr(bold, italic), escape_xml(alt))),
        }
    }
    out
}

fn docx_rpr(bold: bool, italic: bool) -> String {
    let mut props = String::new();
    if bold {
        props.push_str("<w:b/>");
    }
    if italic {
        props.push_str("<w:i/>");
    }
    if props.is_empty() {
        String::new()
    } else {
        format!("<w:rPr>{props}</w:rPr>")
    }
}

fn docx_paragraph(style: Option<&str>, runs: &str) -> String {
    let style_xml = match style {
        Some(name) => format!("<w:pPr><w:pStyle w:val=\"{name}\"/></w:pPr>"),
        None => String::new(),
    };
    format!("<w:p>{style_xml}{runs}</w:p>")
}

fn docx_code_paragraph(code: &str) -> String {
    let mut runs = String::new();
    for (index, line) in code.trim_end_matches('\n').split('\n').enumerate() {
        if index > 0 {
            runs.push_str("<w:r><w:br/></w:r>");
        }
        runs.push_str(&format!("<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", escape_xml(line)));
    }
    docx_paragraph(Some("Code"), &runs)
}

fn docx_image_paragraph(image: &DocxImage, rel_id: &str, doc_pr_id: u32) -> String {
    let max_width = 5_486_400u32; // 6 inch
    let (width, height) = (image.width.max(1), image.height.max(1));
    let (cx, cy) = if width * 9525 > max_width {
        let scale = max_width as f64 / (width as f64 * 9525.0);
        ((width as f64 * 9525.0 * scale) as u32, (height as f64 * 9525.0 * scale) as u32)
    } else {
        (width * 9525, height * 9525)
    };
    let xml = format!(
        "<w:p><w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
<wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:docPr id=\"{doc_pr_id}\" name=\"image{doc_pr_id}\" descr=\"{name}\"/>\
<a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
<a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
<pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
<pic:nvPicPr><pic:cNvPr id=\"{doc_pr_id}\" name=\"{name}\"/><pic:cNvPicPr/></pic:nvPicPr>\
<pic:blipFill><a:blip r:embed=\"{rel_id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
<pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>\
</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>",
        name = escape_xml(&image.name)
    );
    xml
}

fn image_size(data: &[u8]) -> (u32, u32) {
    match image::load_from_memory(data) {
        Ok(decoded) => (decoded.width(), decoded.height()),
        Err(_) => (320, 240),
    }
}

pub fn write_docx(session: &Session, path: &Path) -> Result<(), String> {
    let mut images: Vec<DocxImage> = Vec::new();
    for message in &session.messages {
        for image in &message.images {
            let (width, height) = image_size(&image.data);
            images.push(DocxImage {
                name: image.name.clone(),
                ext: ext_for(&image.mime).to_string(),
                data: image.data.clone(),
                width,
                height,
            });
        }
    }

    let mut body = String::new();
    body.push_str(&docx_paragraph(Some("Title"), &format!("<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", escape_xml(session.title.trim()))));
    body.push_str(&docx_paragraph(
        Some("Meta"),
        &format!(
            "<w:r><w:t xml:space=\"preserve\">模型：{} · 创建：{}</w:t></w:r>",
            escape_xml(session.model.trim()),
            escape_xml(session.created_at.trim())
        ),
    ));
    let mut image_cursor = 0usize;
    let mut doc_pr_id = 1u32;
    let mut index = 0usize;
    for message in &session.messages {
        index += 1;
        let who = if message.is_user() { "你" } else { "助手" };
        let mut heading_text = format!("{index} · {who}");
        if !message.model.trim().is_empty() {
            heading_text.push_str(&format!(" · {}", message.model.trim()));
        }
        if !message.at.trim().is_empty() {
            heading_text.push_str(&format!("　{}", message.at.trim()));
        }
        body.push_str(&docx_paragraph(Some("Heading2"), &format!("<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", escape_xml(&heading_text))));
        let blocks = parse_markdown(&message.text);
        if blocks.is_empty() {
            body.push_str(&docx_paragraph(Some("Meta"), "<w:r><w:t xml:space=\"preserve\">（无文本内容）</w:t></w:r>"));
        }
        for block in &blocks {
            match block {
                Block::Heading(level, inlines) => {
                    let style = match level {
                        1 => "Heading1",
                        2 => "Heading2",
                        _ => "Heading3",
                    };
                    body.push_str(&docx_paragraph(Some(style), &docx_runs(inlines)));
                }
                Block::Paragraph(inlines) => body.push_str(&docx_paragraph(None, &docx_runs(inlines))),
                Block::Code(code) => body.push_str(&docx_code_paragraph(code)),
                Block::List(_, items) => {
                    for item in items {
                        body.push_str(&docx_paragraph(None, &format!("<w:r><w:t xml:space=\"preserve\">• </w:t></w:r>{}", docx_runs(item))));
                    }
                }
                Block::Quote(inlines) => body.push_str(&docx_paragraph(Some("Quote"), &docx_runs(inlines))),
                Block::Rule => body.push_str(&docx_paragraph(Some("Meta"), "<w:r><w:t xml:space=\"preserve\">————</w:t></w:r>")),
            }
        }
        for _ in &message.images {
            let image = &images[image_cursor];
            let rel_id = format!("rId{}", image_cursor + 2);
            body.push_str(&docx_image_paragraph(image, &rel_id, doc_pr_id));
            image_cursor += 1;
            doc_pr_id += 1;
        }
    }
    body.push_str("<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1134\" w:right=\"1134\" w:bottom=\"1134\" w:left=\"1134\"/></w:sectPr>");

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" \
xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><w:body>{body}</w:body></w:document>"
    );

    let styles_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
<w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/>\
<w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Microsoft YaHei\"/><w:sz w:val=\"21\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Title\"><w:name w:val=\"Title\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:spacing w:after=\"120\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"36\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:outlineLvl w:val=\"0\"/><w:spacing w:before=\"200\" w:after=\"80\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"28\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading2\"><w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:outlineLvl w:val=\"1\"/><w:spacing w:before=\"160\" w:after=\"60\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"24\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading3\"><w:name w:val=\"heading 3\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:spacing w:before=\"120\" w:after=\"40\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"22\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Meta\"><w:name w:val=\"Meta\"/><w:basedOn w:val=\"Normal\"/>\
<w:rPr><w:color w:val=\"6b7684\"/><w:sz w:val=\"18\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Code\"><w:name w:val=\"Code\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:shd w:val=\"clear\" w:fill=\"f4f6f9\"/><w:spacing w:after=\"100\"/></w:pPr>\
<w:rPr><w:rFonts w:ascii=\"Consolas\" w:hAnsi=\"Consolas\" w:eastAsia=\"Microsoft YaHei\"/><w:sz w:val=\"18\"/></w:rPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Quote\"><w:name w:val=\"Quote\"/><w:basedOn w:val=\"Normal\"/>\
<w:pPr><w:ind w:left=\"360\"/><w:spacing w:after=\"80\"/></w:pPr><w:rPr><w:i/></w:rPr></w:style>\
</w:styles>";

    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Default Extension=\"jpeg\" ContentType=\"image/jpeg\"/>\
<Default Extension=\"jpg\" ContentType=\"image/jpeg\"/>\
<Default Extension=\"png\" ContentType=\"image/png\"/>\
<Default Extension=\"gif\" ContentType=\"image/gif\"/>\
<Default Extension=\"webp\" ContentType=\"image/webp\"/>\
<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
<Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>\
</Types>";

    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
<Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>\
</Relationships>";

    let mut doc_rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
    );
    for (index, image) in images.iter().enumerate() {
        doc_rels.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{}.{}\"/>",
            index + 2,
            index + 1,
            image.ext
        ));
    }
    doc_rels.push_str("\n</Relationships>");

    let core_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" \
xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><dc:title>{}</dc:title>\
<dc:creator>LLM Router</dc:creator><cp:lastModifiedBy>LLM Router</cp:lastModifiedBy>\
<dcterms:created xsi:type=\"dcterms:W3CDTF\">{}</dcterms:created>\
<dcterms:modified xsi:type=\"dcterms:W3CDTF\">{}</dcterms:modified></cp:coreProperties>",
        escape_xml(session.title.trim()),
        escape_xml(session.created_at.trim()),
        escape_xml(session.created_at.trim())
    );

    let app_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\">\
<Application>LLM Router</Application></Properties>";

    let mut zip = ZipBuilder::new();
    zip.add("[Content_Types].xml", content_types.as_bytes());
    zip.add("_rels/.rels", root_rels.as_bytes());
    zip.add("docProps/core.xml", core_xml.as_bytes());
    zip.add("docProps/app.xml", app_xml.as_bytes());
    zip.add("word/document.xml", document_xml.as_bytes());
    zip.add("word/styles.xml", styles_xml.as_bytes());
    zip.add("word/_rels/document.xml.rels", doc_rels.as_bytes());
    for (index, image) in images.iter().enumerate() {
        zip.add(&format!("word/media/image{}.{}", index + 1, image.ext), &image.data);
    }
    fs::write(path, zip.finish()).map_err(|error| format!("无法写入文件：{error}"))
}

// ---------------------------------------------------------------- PDF

fn browser_path() -> Option<std::path::PathBuf> {
    if let Ok(custom) = std::env::var("LLMROUTER_BROWSER") {
        let path = std::path::PathBuf::from(custom);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(program_files) = std::env::var("ProgramFiles") {
        candidates.push(std::path::PathBuf::from(&program_files).join("Microsoft/Edge/Application/msedge.exe"));
        candidates.push(std::path::PathBuf::from(&program_files).join("Google/Chrome/Application/chrome.exe"));
    }
    if let Ok(program_files_x86) = std::env::var("ProgramFiles(x86)") {
        candidates.push(std::path::PathBuf::from(&program_files_x86).join("Microsoft/Edge/Application/msedge.exe"));
        candidates.push(std::path::PathBuf::from(&program_files_x86).join("Google/Chrome/Application/chrome.exe"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(std::path::PathBuf::from(&local).join("Microsoft/Edge/Application/msedge.exe"));
        candidates.push(std::path::PathBuf::from(&local).join("Google/Chrome/Application/chrome.exe"));
    }
    candidates.into_iter().find(|path| path.is_file())
}

pub fn write_pdf(session: &Session, path: &Path) -> Result<(), String> {
    let browser = browser_path().ok_or_else(|| "未找到 Edge/Chrome，无法生成 PDF；可设置环境变量 LLMROUTER_BROWSER 指向浏览器可执行文件".to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = std::env::temp_dir();
    let html_path = temp.join(format!("llmrouter-export-{stamp}.html"));
    let pdf_path = temp.join(format!("llmrouter-export-{stamp}.pdf"));
    let profile = temp.join(format!("llmrouter-chrome-{stamp}"));
    fs::write(&html_path, html_document(session)).map_err(|error| format!("无法写入临时文件：{error}"))?;
    let _ = fs::create_dir_all(&profile);
    let url = url::Url::from_file_path(&html_path).map_err(|_| "无法生成文件链接".to_string())?.to_string();
    let mut child = match Command::new(&browser)
        .arg("--headless")
        .arg("--disable-gpu")
        .arg("--no-pdf-header-footer")
        .arg("--virtual-time-budget=4000")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--print-to-pdf={}", pdf_path.display()))
        .arg(&url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&html_path);
            let _ = fs::remove_dir_all(&profile);
            return Err(format!("启动浏览器失败：{error}"));
        }
    };
    // 浏览器生成 PDF 后可能不自行退出，最多等待 60 秒再强制结束。
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if pdf_path.exists() {
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            break;
        }
        thread::sleep(Duration::from_millis(120));
    }
    let _ = child.wait();
    let _ = fs::remove_file(&html_path);
    let _ = fs::remove_dir_all(&profile);
    if !pdf_path.exists() {
        return Err("浏览器未生成 PDF".into());
    }
    let data = fs::read(&pdf_path).map_err(|error| format!("无法读取生成的 PDF：{error}"))?;
    let _ = fs::remove_file(&pdf_path);
    fs::write(path, data).map_err(|error| format!("无法写入文件：{error}"))
}

// ---------------------------------------------------------------- ZIP

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct ZipBuilder {
    data: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

impl ZipBuilder {
    fn new() -> Self {
        Self { data: Vec::new(), central: Vec::new(), count: 0 }
    }

    fn add(&mut self, name: &str, content: &[u8]) {
        let crc = crc32(content);
        let offset = self.data.len() as u32;
        let size = content.len() as u32;
        let name_bytes = name.as_bytes();
        let flags = 0x0800u16; // UTF-8 文件名

        let mut header = Vec::with_capacity(30 + name_bytes.len());
        header.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        header.extend_from_slice(&20u16.to_le_bytes());
        header.extend_from_slice(&flags.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // 存储，不压缩
        header.extend_from_slice(&0u16.to_le_bytes()); // 时间
        header.extend_from_slice(&0x21u16.to_le_bytes()); // 日期 1980-01-01
        header.extend_from_slice(&crc.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        header.extend_from_slice(name_bytes);
        self.data.extend_from_slice(&header);
        self.data.extend_from_slice(content);

        let mut central = Vec::with_capacity(46 + name_bytes.len());
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
        self.central.extend_from_slice(&central);
        self.count += 1;
    }

    fn finish(mut self) -> Vec<u8> {
        let central_offset = self.data.len() as u32;
        let central_size = self.central.len() as u32;
        self.data.extend_from_slice(&self.central);
        let mut end = Vec::with_capacity(22);
        end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&self.count.to_le_bytes());
        end.extend_from_slice(&self.count.to_le_bytes());
        end.extend_from_slice(&central_size.to_le_bytes());
        end.extend_from_slice(&central_offset.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        self.data.extend_from_slice(&end);
        self.data
    }
}

// ---------------------------------------------------------------- 编码

pub fn base64_encode(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Session {
        Session {
            title: "测试会话".into(),
            model: "gpt-4o".into(),
            created_at: "2026-12-06 10:00".into(),
            messages: vec![
                Message {
                    role: "user".into(),
                    model: String::new(),
                    at: "2026-12-06 10:00".into(),
                    text: "你好 **粗体**".into(),
                    images: vec![],
                },
                Message {
                    role: "assistant".into(),
                    model: "gpt-4o".into(),
                    at: "2026-12-06 10:01".into(),
                    text: "## 标题\n\n```\ncode\n```\n\n- 一\n- 二".into(),
                    images: vec![],
                },
            ],
        }
    }

    #[test]
    fn crc32_matches_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn markdown_contains_all_messages() {
        let text = session_markdown_with(&sample(), |_, image| image.name.clone());
        assert!(text.contains("# 测试会话"));
        assert!(text.contains("你好 **粗体**"));
        assert!(text.contains("## 标题"));
    }

    #[test]
    fn html_contains_escaped_content() {
        let html = html_document(&sample());
        assert!(html.contains("<strong>粗体</strong>"));
        assert!(html.contains("<h2>标题</h2>"));
    }

    #[test]
    fn docx_zip_has_required_parts() {
        let dir = std::env::temp_dir().join(format!("llmrouter-docx-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.docx");
        write_docx(&sample(), &path).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.windows(2).any(|w| w == b"PK"));
        assert!(String::from_utf8_lossy(&bytes).contains("word/document.xml"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_real_files_for_manual_inspection() {
        let dir = std::env::temp_dir().join("llmrouter-export-verify");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let session = sample();
        let md = dir.join("session.md");
        write_markdown(&session, &md).unwrap();
        let docx = dir.join("session.docx");
        write_docx(&session, &docx).unwrap();
        let pdf = dir.join("session.pdf");
        write_pdf(&session, &pdf).unwrap();
        println!("dir={}", dir.display());
        for path in [&md, &docx, &pdf] {
            println!("{} => {} bytes", path.display(), fs::metadata(path).unwrap().len());
        }
        println!("--- markdown ---\n{}", fs::read_to_string(&md).unwrap());
        assert!(fs::metadata(&pdf).unwrap().len() > 1000);
    }

    #[test]
    fn image_sessions_export_all_formats() {
        // 1x1 PNG
        let png: [u8; 69] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
            0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
            0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let mut session = sample();
        session.messages[0].images.push(Image { name: "图 片.png".into(), mime: "image/png".into(), data: png.to_vec() });
        session.messages[1].images.push(Image { name: "图 片.png".into(), mime: "image/png".into(), data: png.to_vec() });
        let dir = std::env::temp_dir().join("llmrouter-export-image");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let md = dir.join("s.md");
        write_markdown(&session, &md).unwrap();
        let docx = dir.join("s.docx");
        write_docx(&session, &docx).unwrap();
        let pdf = dir.join("s.pdf");
        write_pdf(&session, &pdf).unwrap();
        let text = fs::read_to_string(&md).unwrap();
        assert!(text.contains("_media/"), "markdown 应引用 media 目录: {text}");
        let media = fs::read_dir(dir.join("s_media")).unwrap().count();
        assert_eq!(media, 2, "同名图片应去重为两个文件");
        let bytes = fs::read(&docx).unwrap();
        assert!(bytes.windows(2).any(|w| w == b"PK"));
        assert!(fs::metadata(&pdf).unwrap().len() > 1000);
    }
}
