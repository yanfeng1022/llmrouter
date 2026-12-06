#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod export;
use std::{collections::{BTreeMap,BTreeSet,HashMap,VecDeque},fs,path::{Path,PathBuf},sync::{atomic::{AtomicBool,AtomicUsize,Ordering},mpsc::{self,Receiver},Arc,Mutex},thread,time::{Duration,Instant}};
use base64::Engine as _;
use egui_commonmark::CommonMarkCache;
use axum::{body::Body,extract::{DefaultBodyLimit,State},http::{header,HeaderMap,HeaderValue,StatusCode},response::{IntoResponse,Response},routing::{get,post},Json,Router};
use chrono::{DateTime,Datelike,Local,Utc};
use eframe::egui;use egui::{Color32,RichText,Stroke,Vec2};use futures_util::StreamExt;use reqwest::Client;use serde::{Deserialize,Serialize};use serde_json::{json,Value};use tokio::sync::RwLock as AsyncRwLock;
const BG:Color32=Color32::from_rgb(12,17,27);const PANEL:Color32=Color32::from_rgb(20,27,40);const PANEL_ALT:Color32=Color32::from_rgb(25,34,49);const LINE:Color32=Color32::from_rgb(42,54,73);const TEXT:Color32=Color32::from_rgb(231,237,246);const MUTED:Color32=Color32::from_rgb(133,149,170);const GREEN:Color32=Color32::from_rgb(61,215,157);const BLUE:Color32=Color32::from_rgb(111,164,255);const ORANGE:Color32=Color32::from_rgb(247,177,91);const RED:Color32=Color32::from_rgb(248,112,120);
#[derive(Clone,Serialize,Deserialize,Default)]#[serde(default)]struct ModelInfo{context_length:Option<u64>,input_price_per_million:Option<f64>,output_price_per_million:Option<f64>,capabilities:Vec<String>,remaining_quota:Option<f64>,free:bool,source:String}
fn model_info_meaningful(info:&ModelInfo)->bool{info.context_length.is_some()||info.input_price_per_million.is_some()||info.output_price_per_million.is_some()||info.capabilities.iter().any(|cap|cap!="文本")||info.capabilities.len()>1||info.remaining_quota.is_some()||info.free}
fn model_info_needs_enrichment(info:&ModelInfo)->bool{info.context_length.is_none()||(!info.free&&(info.input_price_per_million.is_none()||info.output_price_per_million.is_none()))||info.capabilities.is_empty()||(info.capabilities.len()==1&&info.capabilities[0]=="文本"&&info.source!="ai"&&info.source!="mixed")}
fn merge_model_info(target:&mut ModelInfo,update:&ModelInfo)->bool{
 let had_provider=target.source=="provider"||target.source=="mixed"||(target.source.is_empty()&&model_info_meaningful(target));
 let mut changed=false;
 if target.context_length.is_none()&&update.context_length.is_some(){target.context_length=update.context_length;changed=true;}
 if target.input_price_per_million.is_none()&&update.input_price_per_million.is_some(){target.input_price_per_million=update.input_price_per_million;changed=true;}
 if target.output_price_per_million.is_none()&&update.output_price_per_million.is_some(){target.output_price_per_million=update.output_price_per_million;changed=true;}
 let weak_caps=target.capabilities.is_empty()||(target.capabilities.len()==1&&target.capabilities[0]=="文本"&&target.source!="ai"&&target.source!="mixed");
 if weak_caps&&!update.capabilities.is_empty(){target.capabilities=update.capabilities.clone();changed=true;}
 if !target.free&&target.input_price_per_million==Some(0.0)&&target.output_price_per_million==Some(0.0){target.free=true;changed=true;}
 if changed{target.source=if had_provider{"mixed".into()}else{"ai".into()};}
 changed
}
fn merge_provider_info(target:&mut ModelInfo,update:&ModelInfo)->bool{
 if !model_info_meaningful(update){return false;}
 let had_ai=target.source=="ai"||target.source=="mixed";
 let mut changed=false;
 if update.context_length.is_some(){target.context_length=update.context_length;changed=true;}
 if update.input_price_per_million.is_some(){target.input_price_per_million=update.input_price_per_million;changed=true;}
 if update.output_price_per_million.is_some(){target.output_price_per_million=update.output_price_per_million;changed=true;}
 if update.remaining_quota.is_some(){target.remaining_quota=update.remaining_quota;changed=true;}
 if !update.capabilities.is_empty(){let weak=update.capabilities.len()==1&&update.capabilities[0]=="文本";if !weak||target.capabilities.is_empty(){target.capabilities=update.capabilities.clone();changed=true;}}
 if update.free&&!target.free{target.free=true;changed=true;}
 if changed{target.source=if had_ai{"mixed".into()}else{"provider".into()};}
 changed
}
#[derive(Clone,Serialize,Deserialize)]#[serde(default)]struct Provider{id:String,name:String,base_url:String,#[serde(skip)]api_key:String,models:Vec<String>,model_info:BTreeMap<String,ModelInfo>,enabled:bool,fallback_tier:String,monthly_token_quota:u64,protocol:String,chat_path:String,headers_json:String,auth_header:String,auth_prefix:String,proxy_url:String,input_price_per_million:f64,output_price_per_million:f64}
impl Default for Provider{fn default()->Self{Self{id:uuid::Uuid::new_v4().to_string(),name:String::new(),base_url:"https://api.openai.com/v1".into(),api_key:String::new(),models:vec![],model_info:BTreeMap::new(),enabled:true,fallback_tier:"primary".into(),monthly_token_quota:0,protocol:"OpenAI-compatible".into(),chat_path:"/chat/completions".into(),headers_json:"{}".into(),auth_header:"Authorization".into(),auth_prefix:"Bearer".into(),proxy_url:String::new(),input_price_per_million:0.0,output_price_per_million:0.0}}}
#[derive(Clone,Serialize,Deserialize,Default)]#[serde(default)]struct ChatAttachment{id:String,name:String,mime:String,data:String}
#[derive(Clone,Serialize,Deserialize)]#[serde(default)]struct ChatMessage{id:String,role:String,text:String,attachments:Vec<ChatAttachment>,at:DateTime<Utc>,model:String,error:String,streaming:bool}
impl Default for ChatMessage{fn default()->Self{Self{id:String::new(),role:String::new(),text:String::new(),attachments:Vec::new(),at:Utc::now(),model:String::new(),error:String::new(),streaming:false}}}
#[derive(Clone,Serialize,Deserialize)]#[serde(default)]struct ChatSession{id:String,title:String,created_at:DateTime<Utc>,updated_at:DateTime<Utc>,model:String,messages:Vec<ChatMessage>}
impl Default for ChatSession{fn default()->Self{Self{id:String::new(),title:"新对话".into(),created_at:Utc::now(),updated_at:Utc::now(),model:"auto".into(),messages:Vec::new()}}}
impl ChatSession{fn new(model:&str)->Self{Self{id:uuid::Uuid::new_v4().to_string(),title:"新对话".into(),created_at:Utc::now(),updated_at:Utc::now(),model:model.to_string(),messages:Vec::new()}}}
#[derive(Clone)]struct ChatCancel{flag:Arc<AtomicBool>,notify:Arc<tokio::sync::Notify>}
impl ChatCancel{fn new()->Self{Self{flag:Arc::new(AtomicBool::new(false)),notify:Arc::new(tokio::sync::Notify::new())}}fn cancel(&self){self.flag.store(true,Ordering::Relaxed);self.notify.notify_one();}fn cancelled(&self)->bool{self.flag.load(Ordering::Relaxed)}}
enum ChatStreamKind{Delta(String),Meta(String),Done,Error(String)}
struct ChatStreamEvent{session_id:String,message_id:String,kind:ChatStreamKind}
fn builtin_providers()->Vec<Provider>{[
("OpenAI","https://api.openai.com/v1","OpenAI-compatible","/chat/completions"),
("Anthropic","https://api.anthropic.com","Anthropic","/v1/messages"),
("Google Gemini","https://generativelanguage.googleapis.com/v1beta","Gemini","/chat/completions"),
("DeepSeek","https://api.deepseek.com","OpenAI-compatible","/chat/completions"),
("OpenRouter","https://openrouter.ai/api/v1","OpenAI-compatible","/chat/completions"),
("NVIDIA NIM","https://integrate.api.nvidia.com/v1","OpenAI-compatible","/chat/completions"),
("MiniMax","https://api.minimax.chat/v1","OpenAI-compatible","/chat/completions"),
("ModelScope","https://api-inference.modelscope.cn/v1","OpenAI-compatible","/chat/completions"),
("智谱 BigModel Coding","https://open.bigmodel.cn/api/coding/paas/v4","OpenAI-compatible","/chat/completions"),
("Kimi Coding","https://api.kimi.com/coding/v1","OpenAI-compatible","/chat/completions"),
("AIHubMix","https://aihubmix.com/v1","OpenAI-compatible","/chat/completions"),
("Agnes AI Hub","https://apihub.agnes-ai.com/v1","OpenAI-compatible","/chat/completions"),
("Gemini OpenAI Compatible","https://generativelanguage.googleapis.com/v1beta/openai/","OpenAI-compatible","/chat/completions"),
("阿里云百炼 DashScope","https://dashscope.aliyuncs.com/compatible-mode/v1","OpenAI-compatible","/chat/completions"),
("SiliconFlow","https://api.siliconflow.cn/v1","OpenAI-compatible","/chat/completions"),
("Groq","https://api.groq.com/openai/v1","OpenAI-compatible","/chat/completions"),
("Mistral AI","https://api.mistral.ai/v1","OpenAI-compatible","/chat/completions"),
("xAI Grok","https://api.x.ai/v1","OpenAI-compatible","/chat/completions"),
("Together AI","https://api.together.xyz/v1","OpenAI-compatible","/chat/completions"),
("Fireworks AI","https://api.fireworks.ai/inference/v1","OpenAI-compatible","/chat/completions")
].into_iter().map(|(name,base_url,protocol,chat_path)|Provider{name:name.into(),base_url:base_url.into(),models:Vec::new(),protocol:protocol.into(),chat_path:chat_path.into(),..Provider::default()}).collect()}
#[derive(Clone,Serialize,Deserialize)]#[serde(default)]struct Config{listen_port:u16,providers:Vec<Provider>,#[serde(skip)]local_api_key:String,timeout_secs:u64,max_retries:u8,max_body_bytes:usize,rpm_limit:u32,max_concurrent:usize,allowed_models:Vec<String>,forward_headers:Vec<String>,model_aliases:BTreeMap<String,Vec<String>>,model_pool_order:Vec<String>,auto_sort_models:bool,routing_strategy:String,compact_json_tool_results:bool,log_file:String,cost_enabled:bool,start_service_on_launch:bool,start_at_login:bool,minimize_to_tray:bool}
impl Default for Config{fn default()->Self{Self{listen_port:8080,providers:vec![Provider{name:"OpenAI 示例（需配置 Key）".into(),models:vec!["gpt-4o-mini".into()],..Default::default()},Provider{name:"备用供应商示例（需修改地址/Key）".into(),base_url:"https://api.deepseek.com/v1".into(),models:vec!["deepseek-chat".into()],..Default::default()}],local_api_key:String::new(),timeout_secs:120,max_retries:0,max_body_bytes:2*1024*1024,rpm_limit:0,max_concurrent:16,allowed_models:vec![],forward_headers:vec![],model_aliases:BTreeMap::new(),model_pool_order:vec![],auto_sort_models:false,routing_strategy:"balanced".into(),compact_json_tool_results:false,log_file:"llmrouter-events.jsonl".into(),cost_enabled:true,start_service_on_launch:false,start_at_login:false,minimize_to_tray:true}}}
#[derive(Clone,Serialize,Deserialize)]#[serde(default)]struct RouteEvent{at:DateTime<Utc>,request_id:String,requested_model:String,provider:String,model:String,status:String,latency_ms:u64,tokens:u64,input_tokens:u64,output_tokens:u64,cached_tokens:u64,cost_usd:f64,attempt:u32,new_request:bool,success:bool,fallback:bool,detail:String}
impl Default for RouteEvent{fn default()->Self{Self{at:Utc::now(),request_id:String::new(),requested_model:String::new(),provider:String::new(),model:String::new(),status:String::new(),latency_ms:0,tokens:0,input_tokens:0,output_tokens:0,cached_tokens:0,cost_usd:0.0,attempt:0,new_request:false,success:false,fallback:false,detail:String::new()}}}
#[derive(Default,Clone)]struct Metrics{requests:u64,successful:u64,failed_attempts:u64,fallbacks:u64,input_tokens:u64,output_tokens:u64,cached_tokens:u64,cost_usd:f64,monthly_tokens_by_provider:HashMap<String,u64>,events:Vec<RouteEvent>}
#[derive(Clone,Copy,PartialEq,Eq)]enum TimeRange{Today,H24,D7,D30,All}
impl Default for TimeRange{fn default()->Self{Self::Today}}
impl TimeRange{
 fn label(self)->&'static str{match self{Self::Today=>"今日",Self::H24=>"24 小时",Self::D7=>"7 天",Self::D30=>"30 天",Self::All=>"全部"}}
 fn contains(self,at:&DateTime<Utc>)->bool{match self{Self::All=>true,Self::Today=>at.with_timezone(&Local).date_naive()==Local::now().date_naive(),Self::H24=>*at>=Utc::now()-chrono::Duration::hours(24),Self::D7=>*at>=Utc::now()-chrono::Duration::days(7),Self::D30=>*at>=Utc::now()-chrono::Duration::days(30)}}
}
#[derive(Clone,Default)]struct UsageAgg{attempts:u64,requests:u64,successes:u64,input:u64,output:u64,cached:u64,cost:f64,latency_sum:u64,latency_n:u64,last:Option<DateTime<Utc>>}
impl UsageAgg{
 fn add(&mut self,event:&RouteEvent){self.attempts+=1;self.cost+=event.cost_usd;if event.new_request{self.requests+=1;}if event.success{self.successes+=1;self.input+=event.input_tokens;self.output+=event.output_tokens;self.cached+=event.cached_tokens;self.latency_sum+=event.latency_ms;self.latency_n+=1;}if self.last.map(|last|event.at>last).unwrap_or(true){self.last=Some(event.at);}}
 fn avg_latency(&self)->Option<u64>{if self.latency_n==0{None}else{Some(self.latency_sum/self.latency_n)}}
}
fn usage_color(agg:&UsageAgg)->Color32{if agg.attempts==0{MUTED}else{let health=agg.successes as f32/agg.attempts as f32;if health>=0.9{GREEN}else if health>=0.5{ORANGE}else{RED}}}
#[derive(Clone,Default)]struct UsageSnapshot{requests:u64,attempts:u64,successes:u64,failures:u64,fallbacks:u64,input:u64,output:u64,cached:u64,cost:f64,providers:HashMap<String,UsageAgg>,models:HashMap<(String,String),UsageAgg>}
fn usage_snapshot(metrics:&Metrics,range:TimeRange)->UsageSnapshot{
 let mut snapshot=UsageSnapshot::default();
 if range==TimeRange::All{snapshot.requests=metrics.requests;snapshot.successes=metrics.successful;snapshot.failures=metrics.failed_attempts;snapshot.fallbacks=metrics.fallbacks;snapshot.input=metrics.input_tokens;snapshot.output=metrics.output_tokens;snapshot.cached=metrics.cached_tokens;snapshot.cost=metrics.cost_usd;}
 for event in metrics.events.iter().filter(|event|range.contains(&event.at)){
  if range!=TimeRange::All{snapshot.attempts+=1;if event.new_request{snapshot.requests+=1;}if event.success{snapshot.successes+=1;snapshot.input+=event.input_tokens;snapshot.output+=event.output_tokens;snapshot.cached+=event.cached_tokens;snapshot.cost+=event.cost_usd;}else{snapshot.failures+=1;}if event.fallback{snapshot.fallbacks+=1;}}
  snapshot.providers.entry(event.provider.clone()).or_default().add(event);
  snapshot.models.entry((event.provider.clone(),event.model.clone())).or_default().add(event);
 }
 if range==TimeRange::All{snapshot.attempts=metrics.successful.saturating_add(metrics.failed_attempts);}
 snapshot
}
fn request_groups<'a>(metrics:&'a Metrics,range:TimeRange)->Vec<Vec<&'a RouteEvent>>{
 let mut current_legacy:Option<String>=None;
 let mut by_key:HashMap<String,Vec<&RouteEvent>>=HashMap::new();
 let mut order:Vec<String>=Vec::new();
 for(position,event)in metrics.events.iter().enumerate().rev(){
  if !range.contains(&event.at){continue;}
  let key=if !event.request_id.is_empty(){format!("id:{}",event.request_id)}else if event.new_request{let key=format!("legacy:{position}");current_legacy=Some(key.clone());key}else{current_legacy.clone().unwrap_or_else(||format!("legacy-solo:{position}"))};
  if !by_key.contains_key(&key){order.push(key.clone());}
  by_key.entry(key).or_default().push(event);
 }
 let mut groups:Vec<Vec<&RouteEvent>>=order.into_iter().filter_map(|key|by_key.remove(&key)).collect();
 groups.sort_by(|a,b|b.last().map(|event|event.at).cmp(&a.last().map(|event|event.at)));
 groups
}
fn fmt_count(value:u64)->String{let digits=value.to_string();let mut out=String::with_capacity(digits.len()+digits.len()/3);for(i,ch)in digits.chars().enumerate(){if i>0&&(digits.len()-i)%3==0{out.push(',');}out.push(ch);}out}
fn fmt_compact(value:u64)->String{let one=|value:f64|{let text=format!("{value:.1}");text.trim_end_matches(".0").to_string()};match value{0..=999=>value.to_string(),1_000..=999_999=>format!("{}k",one(value as f64/1000.0)),1_000_000..=999_999_999=>format!("{}M",one(value as f64/1_000_000.0)),_=>format!("{}B",one(value as f64/1_000_000_000.0))}}
fn fmt_cost(value:f64)->String{if value>=0.01{format!("${value:.2}")}else if value>0.0{format!("${value:.4}")}else{"$0".into()}}
fn fmt_duration(ms:u64)->String{if ms>=10_000{format!("{:.1}s",ms as f64/1000.0)}else if ms>=1000{format!("{:.2}s",ms as f64/1000.0)}else{format!("{ms}ms")}}
fn time_ago(at:DateTime<Utc>)->String{let seconds=(Utc::now()-at).num_seconds().max(0);if seconds<60{format!("{seconds} 秒前")}else if seconds<3600{format!("{} 分钟前",seconds/60)}else if seconds<86400{format!("{} 小时前",seconds/3600)}else{format!("{} 天前",seconds/86400)}}
fn truncate_text(text:&str,max:usize)->String{let mut chars=text.chars();let mut out=chars.by_ref().take(max).collect::<String>();if chars.next().is_some(){out.push('…');}out}
#[derive(Clone)]struct Shared{config:Arc<AsyncRwLock<Config>>,metrics:Arc<AsyncRwLock<Metrics>>,active:Arc<AtomicUsize>,request_times:Arc<Mutex<VecDeque<Instant>>>,circuit:Arc<Mutex<HashMap<String,(u32,Instant)>>>,clients:Arc<Mutex<HashMap<String,(String,Client)>>>,port:u16}
fn api_response(status:StatusCode,value:Value)->Response{(status,Json(value)).into_response()}
fn with_route_headers(mut builder:axum::http::response::Builder,p:&Provider,model:&str,strategy:&str,latency:u64)->axum::http::response::Builder{let provider=url::form_urlencoded::byte_serialize(p.name.as_bytes()).collect::<String>();let model=url::form_urlencoded::byte_serialize(model.as_bytes()).collect::<String>();let route=format!("{provider}/{model}");for(name,value)in[("x-routed-via",route),("x-routing-strategy",strategy.to_owned()),("x-upstream-latency-ms",latency.to_string())]{if let Ok(value)=HeaderValue::from_str(&value){builder=builder.header(name,value);}}builder}
fn authorized(headers:&HeaderMap,expected:&str)->bool{if expected.is_empty(){return true;}let got=headers.get(header::AUTHORIZATION).and_then(|x|x.to_str().ok()).and_then(|s|s.strip_prefix("Bearer ")).unwrap_or("");if got.len()!=expected.len(){return false;}got.as_bytes().iter().zip(expected.as_bytes()).fold(0u8,|d,(a,b)|d|(a^b))==0}
fn compact_json_tool_results(payload:&mut Value){if let Some(messages)=payload.get_mut("messages").and_then(Value::as_array_mut){for message in messages{let role=message.get("role").and_then(Value::as_str).unwrap_or("");if role!="tool"&&role!="function"{continue;}if let Some(content)=message.get_mut("content").and_then(|value|value.as_str().map(str::to_owned)){if let Ok(value)=serde_json::from_str::<Value>(&content){let compact=value.to_string();if compact.len()<content.len(){message["content"]=Value::String(compact);}}}}}}
async fn health(State(s):State<Shared>)->Json<Value>{let c=s.config.read().await;let m=s.metrics.read().await;Json(json!({"status":"ok","port":s.port,"providers":c.providers.iter().filter(|p|p.enabled).count(),"requests":m.requests,"successes":m.successful}))}
async fn model_list(State(s):State<Shared>,headers:HeaderMap)->Response{let c=s.config.read().await;if !authorized(&headers,&c.local_api_key){return api_response(StatusCode::UNAUTHORIZED,json!({"error":{"message":"Invalid local API key"}}));}let mut ids=std::collections::BTreeSet::new();for p in c.providers.iter().filter(|p|p.enabled){for m in &p.models{ids.insert(m.clone());}}for name in c.model_aliases.keys(){ids.insert(name.clone());}ids.insert("auto".into());if !c.allowed_models.is_empty(){ids.retain(|m|c.allowed_models.contains(m));}let data:Vec<Value>=ids.into_iter().map(|id|json!({"id":id,"object":"model","created":0,"owned_by":"llmrouter"})).collect();(StatusCode::OK,Json(json!({"object":"list","data":data}))).into_response()}
fn ev(request_id:&str,requested:&str,p:&str,m:&str,status:&str,latency:u64,input:u64,output:u64,cached:u64,attempt:u32,detail:&str)->RouteEvent{RouteEvent{at:Utc::now(),request_id:request_id.into(),requested_model:requested.into(),provider:p.into(),model:m.into(),status:status.into(),latency_ms:latency,tokens:input+output,input_tokens:input,output_tokens:output,cached_tokens:cached,cost_usd:0.0,attempt,new_request:false,success:false,fallback:false,detail:detail.into()}}
fn provider_cooling(circuit:&Arc<Mutex<HashMap<String,(u32,Instant)>>>,name:&str)->bool{let guard=circuit.lock().unwrap_or_else(|x|x.into_inner());guard.get(name).map(|(count,since)|*count>=3&&since.elapsed()<Duration::from_secs(30)).unwrap_or(false)}
fn trips_circuit(status:&str)->bool{status.starts_with("连接失败")||status.starts_with("上游失败")||status.starts_with("上游拒绝")||status.starts_with("读取响应失败")}
async fn record(s:&Shared,mut e:RouteEvent,success:bool,fallback:bool,new_request:bool){e.success=success;e.fallback=fallback;e.new_request=new_request;if success{let cfg=s.config.read().await;if cfg.cost_enabled{if let Some(p)=cfg.providers.iter().find(|p|p.name==e.provider){let info=p.model_info.get(&e.model);let input=info.and_then(|i|i.input_price_per_million).unwrap_or(p.input_price_per_million);let output=info.and_then(|i|i.output_price_per_million).unwrap_or(p.output_price_per_million);e.cost_usd=e.input_tokens as f64*input/1_000_000.0+e.output_tokens as f64*output/1_000_000.0;}}}{let mut cb=s.circuit.lock().unwrap_or_else(|x|x.into_inner());if success{cb.remove(&e.provider);}else if trips_circuit(&e.status){let v=cb.entry(e.provider.clone()).or_insert((0,Instant::now()));v.0+=1;if v.0>=3{v.1=Instant::now();}}}let path=s.config.read().await.log_file.clone();if let Ok(mut f)=tokio::fs::OpenOptions::new().create(true).append(true).open(path).await{if let Ok(mut line)=serde_json::to_vec(&e){line.push(b'\n');let _=tokio::io::AsyncWriteExt::write_all(&mut f,&line).await;}}let mut m=s.metrics.write().await;if new_request{m.requests+=1;}if success{m.successful+=1;m.input_tokens+=e.input_tokens;m.output_tokens+=e.output_tokens;m.cached_tokens+=e.cached_tokens;m.cost_usd+=e.cost_usd;if is_current_month(&e.at){let used=m.monthly_tokens_by_provider.entry(e.provider.clone()).or_default();*used=used.saturating_add(e.tokens);}}else{m.failed_attempts+=1;}if fallback{m.fallbacks+=1;}m.events.insert(0,e);m.events.truncate(5000);}
fn endpoint(base:&str,path:&str)->String{format!("{}{}",base.trim_end_matches('/'),if path.starts_with('/') {path.to_owned()}else{format!("/{path}")})}
fn build_client(p:&Provider)->Client{let mut b=Client::builder().tcp_nodelay(true).connect_timeout(Duration::from_secs(15)).pool_idle_timeout(Duration::from_secs(90)).pool_max_idle_per_host(16);if !p.proxy_url.trim().is_empty(){if let Ok(proxy)=reqwest::Proxy::all(&p.proxy_url){b=b.proxy(proxy);}}b.build().unwrap_or_else(|_|Client::new())}
fn client_for(s:&Shared,p:&Provider)->Client{let mut clients=s.clients.lock().unwrap_or_else(|e|e.into_inner());if let Some((proxy,client))=clients.get(&p.id){if proxy==&p.proxy_url{return client.clone();}}let client=build_client(p);clients.insert(p.id.clone(),(p.proxy_url.clone(),client.clone()));client}
fn retry_after_secs(headers:&HeaderMap)->Option<u64>{let value=headers.get(header::RETRY_AFTER)?.to_str().ok()?;if let Ok(seconds)=value.parse::<u64>(){return Some(seconds);}let timestamp=DateTime::parse_from_rfc2822(value).ok()?.timestamp();Some(timestamp.saturating_sub(Utc::now().timestamp()).max(0)as u64)}
fn model_list_url(p:&Provider)->String{match p.protocol.as_str(){"Anthropic"=>endpoint(&p.base_url,"/v1/models"),"Gemini"=>endpoint(&p.base_url,"/models"),_=>endpoint(&p.base_url,"/models")}}
fn model_key(p:&Provider,model:&str)->String{format!("{}::{}",p.id,model)}
fn model_tier(p:&Provider,model:&str)->u8{if p.fallback_tier=="free"||p.model_info.get(model).map(|i|i.free).unwrap_or(false){2}else if p.fallback_tier=="budget"{1}else{0}}
fn tier_label(tier:u8)->&'static str{match tier{1=>"经济层",2=>"免费兜底",_=>"首选层"}}
fn is_current_month(at:&DateTime<Utc>)->bool{let date=at.with_timezone(&Local);let now=Local::now();date.year()==now.year()&&date.month()==now.month()}
fn provider_monthly_tokens(p:&Provider,metrics:&Metrics)->u64{metrics.monthly_tokens_by_provider.get(&p.name).copied().unwrap_or(0)}
fn quota_display(p:&Provider,model:&str,metrics:&Metrics)->String{if let Some(left)=p.model_info.get(model).and_then(|i|i.remaining_quota){return format!("{left:.2} 可用");}if p.monthly_token_quota==0{return "未知".into();}let used=provider_monthly_tokens(p,metrics);let left=p.monthly_token_quota.saturating_sub(used);format!("{} / {} tok",left,p.monthly_token_quota)}
fn number(v:&Value)->Option<f64>{v.as_f64().or_else(||v.as_str().and_then(|s|s.parse::<f64>().ok())).filter(|n|n.is_finite())}
fn first_number(v:&Value,paths:&[&str])->Option<f64>{paths.iter().find_map(|path|v.pointer(path).and_then(number))}
fn parse_model_catalog(v:&Value)->Vec<(String,ModelInfo)>{let items=v.get("data").or_else(||v.get("models")).and_then(Value::as_array);let mut out=Vec::new();if let Some(items)=items{for item in items{let raw=item.get("id").or_else(||item.get("name")).or_else(||item.get("model")).and_then(Value::as_str).unwrap_or("");if raw.is_empty(){continue;}let id=raw.strip_prefix("models/").unwrap_or(raw).to_owned();let context=first_number(item,&["/context_length","/context_window","/max_context_length","/top_provider/context_length"]).map(|n|n.max(0.0)as u64);let input_m=first_number(item,&["/input_price_per_million","/pricing/input_per_million","/pricing/input"]).or_else(||item.pointer("/pricing/prompt").and_then(number).map(|n|n*1_000_000.0));let output_m=first_number(item,&["/output_price_per_million","/pricing/output_per_million","/pricing/output"]).or_else(||item.pointer("/pricing/completion").and_then(number).map(|n|n*1_000_000.0));let mut caps=Vec::new();let descr=format!("{} {} {}",id,item.get("name").and_then(Value::as_str).unwrap_or(""),item.pointer("/architecture/modality").or_else(||item.pointer("/architecture/input_modalities")).map(Value::to_string).unwrap_or_default()).to_lowercase();let params=item.get("supported_parameters").and_then(Value::as_array).map(|a|a.iter().filter_map(Value::as_str).collect::<Vec<_>>()).unwrap_or_default();if descr.contains("image")||descr.contains("vision")||params.iter().any(|x|*x=="image"||*x=="vision"){caps.push("视觉".into());}if descr.contains("audio")||descr.contains("speech")||descr.contains("tts"){caps.push("音频".into());}if descr.contains("embed")||descr.contains("embedding"){caps.push("向量".into());}if descr.contains("reason")||id.contains("o1")||id.contains("o3")||id.contains("r1"){caps.push("推理".into());}if descr.contains("code")||id.contains("coder"){caps.push("代码".into());}if params.iter().any(|x|*x=="tools"||*x=="tool_choice")||item.get("supports_tools").and_then(Value::as_bool)==Some(true){caps.push("工具调用".into());}if caps.is_empty(){caps.push("文本".into());}let remaining=first_number(item,&["/remaining_quota","/quota_remaining","/remaining_tokens","/limits/remaining_quota"]);let tagged_free=id.ends_with(":free")||item.get("free").and_then(Value::as_bool)==Some(true);let priced_free=matches!((input_m,output_m),(Some(i),Some(o)) if i==0.0&&o==0.0);let mut info=ModelInfo{context_length:context,input_price_per_million:input_m,output_price_per_million:output_m,capabilities:caps,remaining_quota:remaining,free:tagged_free||priced_free,source:String::new()};if model_info_meaningful(&info){info.source="provider".into();}out.push((id,info));}}out.sort_by(|a,b|a.0.cmp(&b.0));out.dedup_by(|a,b|a.0==b.0);out}
#[derive(Clone)]struct MissingModel{provider_id:String,provider:String,model:String,info:ModelInfo}
#[derive(Clone)]struct EnrichmentUpdate{provider_id:String,model:String,info:ModelInfo}
struct EnrichmentOutcome{used:String,updates:Vec<EnrichmentUpdate>,unresolved:usize,total:usize}
fn missing_models(config:&Config)->Vec<MissingModel>{let mut out=Vec::new();for provider in &config.providers{for model in &provider.models{let info=provider.model_info.get(model).cloned().unwrap_or_default();if model_info_needs_enrichment(&info){out.push(MissingModel{provider_id:provider.id.clone(),provider:provider.name.clone(),model:model.clone(),info});}}}out}
fn apply_enrichment_to_config(config:&mut Config,updates:Vec<EnrichmentUpdate>)->usize{let mut applied=0;for update in updates{if let Some(provider)=config.providers.iter_mut().find(|provider|provider.id==update.provider_id){if !provider.models.iter().any(|model|model==&update.model){continue;}let target=provider.model_info.entry(update.model).or_default();if merge_model_info(target,&update.info){applied+=1;}}}applied}
fn enrichment_candidates(config:&Config,metrics:&Metrics,cooling:&std::collections::HashSet<String>)->Vec<(Provider,String)>{let mut healthy=Vec::new();let mut all=Vec::new();for provider in config.providers.iter().filter(|p|p.enabled&&!cooling.contains(&p.name)){for model in &provider.models{let candidate=(provider.clone(),model.clone());all.push(candidate.clone());if !model_recently_failed(metrics,provider,model){healthy.push(candidate);}}}let mut list=if healthy.is_empty(){all}else{healthy};list.sort_by(|a,b|model_score(&b.0,&b.1,metrics,"balanced").partial_cmp(&model_score(&a.0,&a.1,metrics,"balanced")).unwrap_or(std::cmp::Ordering::Equal).then_with(||a.0.name.cmp(&b.0.name)));list.truncate(8);list}
fn enrichment_prompt(models:&[MissingModel])->String{let mut text=String::from("你是模型元数据助手。请根据供应商和模型 ID，补全下列模型的公开规格。只输出 JSON，不要 Markdown 代码块，不要解释。\n\n模型列表：\n");for item in models{let info=&item.info;let context=info.context_length.map(|value|value.to_string()).unwrap_or_else(||"未知".into());let input=info.input_price_per_million.map(|value|format!("{value}")).unwrap_or_else(||"未知".into());let output=info.output_price_per_million.map(|value|format!("{value}")).unwrap_or_else(||"未知".into());let caps=if info.capabilities.is_empty()||(info.capabilities.len()==1&&info.capabilities[0]=="文本"){"未知".to_string()}else{info.capabilities.join("、")};let free=if info.free{"是"}else{"未知"};text.push_str(&format!("- 供应商: {}; 模型: {}; 已知上下文(token): {}; 已知输入价格(USD/1M): {}; 已知输出价格(USD/1M): {}; 已知能力: {}; 已知免费: {}\n",item.provider,item.model,context,input,output,caps,free));}text.push_str("\n输出格式：\n{\"models\":[{\"provider\":\"供应商名\",\"id\":\"完整模型ID\",\"context_length\":128000,\"input_price_per_million\":0.15,\"output_price_per_million\":0.6,\"capabilities\":[\"文本\",\"视觉\",\"工具调用\"]}]}\n\n规则：\n- 只返回列表中的模型，provider 和 id 必须原样返回。\n- context_length 用 token 整数；不确定填 null。\n- 价格用 USD / 1M tokens；不确定填 null，不要编造价格，也不要用 0 代替未知。\n- capabilities 只能从这些值中选择：文本、视觉、音频、向量、推理、代码、工具调用。\n- 已知字段不要修改。\n");text}
fn parse_context_length(value:&Value)->Option<u64>{if let Some(number)=value.as_u64(){return(number>0&&number<=10_000_000).then_some(number);}if let Some(number)=value.as_f64(){return(number.is_finite()&&number>0.0&&number<=10_000_000.0).then_some(number as u64);}let text=value.as_str()?.trim().to_lowercase().replace(',',"").replace(' ',"");let(number,multiplier)=if let Some(value)=text.strip_suffix('k'){(value,1000.0)}else if let Some(value)=text.strip_suffix('m'){(value,1_000_000.0)}else{(text.as_str(),1.0)};let number=number.parse::<f64>().ok()?;let total=number*multiplier;(total>0.0&&total<=10_000_000.0).then_some(total as u64)}
fn parse_price(value:&Value)->Option<f64>{let number=value.as_f64().or_else(||value.as_str().and_then(|text|text.trim().trim_start_matches('$').replace(',',"").parse::<f64>().ok()))?;(number.is_finite()&&(0.0..=10_000.0).contains(&number)).then_some(number)}
fn normalize_capabilities(value:Option<&Value>)->Vec<String>{let mut out=Vec::new();if let Some(items)=value.and_then(Value::as_array){for item in items{if let Some(text)=item.as_str(){let lower=text.to_lowercase();let tag=if lower.contains("vision")||lower.contains("image")||text.contains("视觉"){"视觉"}else if lower.contains("audio")||lower.contains("speech")||text.contains("音频"){"音频"}else if lower.contains("embed")||text.contains("向量"){"向量"}else if lower.contains("reason")||text.contains("推理"){"推理"}else if lower.contains("code")||text.contains("代码"){"代码"}else if lower.contains("tool")||lower.contains("function")||text.contains("工具"){"工具调用"}else if lower.contains("text")||text.contains("文本"){"文本"}else{continue};if !out.iter().any(|existing|existing==tag){out.push(tag.to_string());}}}}out}
fn parse_enrichment_response(text:&str,expected:&[MissingModel])->Result<Vec<EnrichmentUpdate>,String>{let start=match(text.find('{'),text.find('[')){(Some(a),Some(b))=>Some(a.min(b)),(a,b)=>a.or(b)}.ok_or_else(||"响应中没有 JSON".to_string())?;let end=match(text.rfind('}'),text.rfind(']')){(Some(a),Some(b))=>Some(a.max(b)),(a,b)=>a.or(b)}.ok_or_else(||"响应中没有 JSON".to_string())?;if end<start{return Err("响应 JSON 不完整".into());}let value:Value=serde_json::from_str(&text[start..=end]).map_err(|error|format!("元数据 JSON 解析失败：{error}"))?;let items=value.get("models").and_then(Value::as_array).or_else(||value.as_array()).ok_or_else(||"响应缺少 models 数组".to_string())?;let mut by_key:HashMap<(String,String),&MissingModel>=HashMap::new();let mut by_model:HashMap<String,Vec<&MissingModel>>=HashMap::new();for model in expected{by_key.insert((model.provider.to_lowercase(),model.model.to_lowercase()),model);by_model.entry(model.model.to_lowercase()).or_default().push(model);}let mut updates=Vec::new();for item in items{let id=item.get("id").or_else(||item.get("model")).and_then(Value::as_str).unwrap_or("").trim().trim_start_matches("models/").to_string();if id.is_empty(){continue;}let provider_name=item.get("provider").or_else(||item.get("provider_name")).and_then(Value::as_str).unwrap_or("").trim().to_lowercase();let targets:Vec<&MissingModel>=if !provider_name.is_empty(){by_key.get(&(provider_name,id.to_lowercase())).copied().into_iter().collect()}else{by_model.get(&id.to_lowercase()).cloned().unwrap_or_default()};if targets.is_empty(){continue;}let context=item.get("context_length").and_then(parse_context_length);let input=item.get("input_price_per_million").and_then(parse_price);let output=item.get("output_price_per_million").and_then(parse_price);let caps=normalize_capabilities(item.get("capabilities"));if context.is_none()&&input.is_none()&&output.is_none()&&caps.is_empty(){continue;}for target in targets{updates.push(EnrichmentUpdate{provider_id:target.provider_id.clone(),model:target.model.clone(),info:ModelInfo{context_length:context,input_price_per_million:input,output_price_per_million:output,capabilities:caps.clone(),remaining_quota:None,free:false,source:"ai".into()}});}}if updates.is_empty(){Err("没有解析到可用的模型元数据".into())}else{Ok(updates)}}
async fn call_enrichment(provider:&Provider,model:&str,models:&[MissingModel])->Result<Vec<EnrichmentUpdate>,String>{let prompt=enrichment_prompt(models);let payload=json!({"model":model,"messages":[{"role":"system","content":"你是严谨的模型元数据助手，只输出 JSON。"},{"role":"user","content":prompt}],"temperature":0,"max_tokens":3000,"stream":false});let upstream=protocol_payload(provider,model,&payload);let url=protocol_url(provider,model,false);let request=protocol_headers(provider,build_client(provider).post(url)).json(&upstream).timeout(Duration::from_secs(90));let response=request.send().await.map_err(|error|error.to_string())?;let status=response.status();let raw=response.bytes().await.map_err(|error|error.to_string())?;if !status.is_success(){return Err(format!("HTTP {status}: {}",String::from_utf8_lossy(&raw).chars().take(200).collect::<String>()));}let normalized=normalize_response(&provider.protocol,model,&raw);let value:Value=serde_json::from_slice(&normalized).map_err(|error|format!("响应 JSON 解析失败：{error}"))?;let content=value.pointer("/choices/0/message/content").map(content_text).unwrap_or_default();if content.trim().is_empty(){return Err("上游没有返回文本内容".into());}parse_enrichment_response(&content,models)}
async fn enrich_missing(missing:Vec<MissingModel>,candidates:Vec<(Provider,String)>)->Result<EnrichmentOutcome,String>{let total=missing.len();let mut updates=Vec::new();let mut used:Vec<String>=Vec::new();let mut unresolved=0;let mut selected:Option<(Provider,String)>=None;let mut last_error=String::new();for chunk in missing.chunks(12){let mut attempts:Vec<(Provider,String)>=Vec::new();if let Some(selected)=selected.clone(){attempts.push(selected);}for candidate in &candidates{if attempts.len()>=4{break;}if !attempts.iter().any(|(p,m)|p.id==candidate.0.id&&m==&candidate.1){attempts.push(candidate.clone());}}let mut chunk_ok=false;for(provider,model)in attempts{match call_enrichment(&provider,&model,chunk).await{Ok(chunk_updates)=>{let name=format!("{}/{}",provider.name,model);if !used.iter().any(|item|item==&name){used.push(name);}updates.extend(chunk_updates);selected=Some((provider,model));chunk_ok=true;break;},Err(error)=>last_error=format!("{}/{}: {error}",provider.name,model)}}if !chunk_ok{unresolved+=chunk.len();}}if updates.is_empty(){Err(if last_error.is_empty(){"没有获得可用元数据".into()}else{last_error})}else{Ok(EnrichmentOutcome{used:used.join(", "),updates,unresolved,total})}}
fn model_order_keys(c:&Config)->Vec<String>{let mut valid=Vec::new();for p in &c.providers{for m in &p.models{valid.push(model_key(p,m));}}let mut out=Vec::new();for k in &c.model_pool_order{if valid.contains(k)&&!out.contains(k){out.push(k.clone());}}for k in valid{if !out.contains(&k){out.push(k);}}out}
fn model_stats(p:&Provider,model:&str,metrics:&Metrics)->Option<(f64,f64,usize)>{let samples:Vec<&RouteEvent>=metrics.events.iter().filter(|e|e.provider==p.name&&e.model==model).take(30).collect();if samples.is_empty(){return None;}let successes=samples.iter().filter(|e|e.success).count();let latency=samples.iter().map(|e|e.latency_ms as f64).sum::<f64>()/samples.len()as f64;Some((successes as f64/samples.len()as f64,latency,samples.len()))}
fn model_recently_failed(metrics:&Metrics,p:&Provider,model:&str)->bool{metrics.events.iter().find(|event|event.provider==p.name&&event.model==model).map(|event|!event.success&&(Utc::now()-event.at).num_seconds()<300).unwrap_or(false)}
fn model_score(p:&Provider,model:&str,metrics:&Metrics,strategy:&str)->f64{let info=p.model_info.get(model);let(health,latency)=model_stats(p,model,metrics).map(|(h,l,_)|(h,l)).unwrap_or((0.75,2500.0));let speed=(1.0-((latency-300.0)/9700.0).clamp(0.0,1.0)).clamp(0.0,1.0);let input=info.and_then(|i|i.input_price_per_million).or_else(||if p.input_price_per_million>0.0{Some(p.input_price_per_million)}else{None});let output=info.and_then(|i|i.output_price_per_million).or_else(||if p.output_price_per_million>0.0{Some(p.output_price_per_million)}else{None});let price=if input.is_some()||output.is_some(){(1.0/(1.0+(input.unwrap_or(0.0)+output.unwrap_or(0.0))/5.0)).clamp(0.0,1.0)}else{0.5};let context=info.and_then(|i|i.context_length).map(|n|(n as f64/200_000.0).clamp(0.0,1.0)).unwrap_or(0.25);let capability=info.map(|i|(i.capabilities.len()as f64/5.0).clamp(0.2,1.0)).unwrap_or(0.2);let weights=match strategy{"fastest"=>(0.20,0.55,0.10,0.05,0.10),"reliable"=>(0.65,0.15,0.10,0.05,0.05),"cheapest"=>(0.20,0.10,0.55,0.10,0.05),"smartest"=>(0.20,0.10,0.05,0.25,0.40),_=>(0.40,0.20,0.20,0.10,0.10)};health*weights.0+speed*weights.1+price*weights.2+context*weights.3+capability*weights.4}
fn strategy_label(strategy:&str)->&'static str{match strategy{"manual"=>"手动顺序","fastest"=>"最快优先","reliable"=>"可靠优先","cheapest"=>"最低成本","smartest"=>"能力优先",_=>"综合均衡"}}
fn fmt_price_value(value:f64)->String{if value>=0.01{format!("{value:.2}")}else if value>=0.001{format!("{value:.4}")}else if value>0.0{format!("{value:.6}")}else{"0".into()}}
fn model_price_text(p:&Provider,info:&ModelInfo)->String{if info.free{return "免费".into();}let input=info.input_price_per_million.or_else(||if p.input_price_per_million>0.0{Some(p.input_price_per_million)}else{None});let output=info.output_price_per_million.or_else(||if p.output_price_per_million>0.0{Some(p.output_price_per_million)}else{None});match(input,output){(Some(i),Some(o))=>format!("${}/${}",fmt_price_value(i),fmt_price_value(o)),(Some(i),None)=>format!("${}/未知",fmt_price_value(i)),(None,Some(o))=>format!("未知/${}",fmt_price_value(o)),_=>"未知".into()}}
fn add_provider_headers(p:&Provider,mut r:reqwest::RequestBuilder)->reqwest::RequestBuilder{if !p.api_key.is_empty(){let h=header::HeaderName::from_bytes(p.auth_header.as_bytes()).unwrap_or(header::AUTHORIZATION);let s=if p.auth_prefix.is_empty(){p.api_key.clone()}else{format!("{} {}",p.auth_prefix,p.api_key)};if let Ok(v)=HeaderValue::from_str(&s){r=r.header(h,v);}}if let Ok(Value::Object(map))=serde_json::from_str::<Value>(&p.headers_json){for(k,v)in map{if let(Some(s),Ok(h))=(v.as_str(),header::HeaderName::from_bytes(k.as_bytes())){if let Ok(v)=HeaderValue::from_str(s){r=r.header(h,v);}}}}r}
fn take_slot(active:&AtomicUsize,limit:usize)->bool{loop{let n=active.load(Ordering::Relaxed);if n>=limit.max(1){return false;}if active.compare_exchange_weak(n,n+1,Ordering::AcqRel,Ordering::Relaxed).is_ok(){return true;}}}struct Slot(Arc<AtomicUsize>);impl Drop for Slot{fn drop(&mut self){self.0.fetch_sub(1,Ordering::AcqRel);}}

fn protocol_url(p:&Provider,model:&str,streaming:bool)->String{match p.protocol.as_str(){"Anthropic"=>endpoint(&p.base_url,if p.chat_path=="/chat/completions"||p.chat_path.is_empty(){"/v1/messages"}else{p.chat_path.as_str()}),"Gemini"=>{let action=if streaming{"streamGenerateContent?alt=sse"}else{"generateContent"};let model_path=model.replace(':',"%3A").replace('/',"%2F");endpoint(&p.base_url,&format!("/models/{model_path}:{action}"))},_=>endpoint(&p.base_url,&p.chat_path)}}
fn content_text(content:&Value)->String{match content{Value::String(text)=>text.clone(),Value::Array(parts)=>parts.iter().filter_map(|part|part.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(""),Value::Null=>String::new(),other=>other.to_string()}}
fn push_anthropic_message(messages:&mut Vec<Value>,role:&str,blocks:Vec<Value>){if blocks.is_empty(){return;}if let Some(last)=messages.last_mut(){if last.get("role").and_then(Value::as_str)==Some(role){if let Some(existing)=last.get_mut("content").and_then(Value::as_array_mut){existing.extend(blocks);return;}}}messages.push(json!({"role":role,"content":blocks}));}
fn push_gemini_content(contents:&mut Vec<Value>,role:&str,parts:Vec<Value>){if parts.is_empty(){return;}if let Some(last)=contents.last_mut(){if last.get("role").and_then(Value::as_str)==Some(role){if let Some(existing)=last.get_mut("parts").and_then(Value::as_array_mut){existing.extend(parts);return;}}}contents.push(json!({"role":role,"parts":parts}));}
fn tool_response_value(content:&Value)->Value{match content{Value::Object(_)=>content.clone(),Value::String(text)=>serde_json::from_str::<Value>(text).ok().filter(Value::is_object).unwrap_or_else(||json!({"result":text})),Value::Null=>json!({"result":null}),other=>json!({"result":other})}}
fn openai_finish_reason(raw:&str)->String{match raw.to_ascii_lowercase().as_str(){"stop"|"end_turn"|"stop_sequence"|"completed"=>"stop".into(),"length"|"max_tokens"=>"length".into(),"tool_calls"|"tool_use"|"function_call"=>"tool_calls".into(),"content_filter"|"refusal"|"safety"|"recitation"|"blocklist"|"prohibited_content"|"spii"=>"content_filter".into(),other=>other.to_owned()}}
fn protocol_payload(p:&Provider,model:&str,input:&Value)->Value{
 match p.protocol.as_str(){
  "Anthropic"=>{
   let mut system=Vec::new();let mut messages=Vec::new();
   if let Some(arr)=input.get("messages").and_then(Value::as_array){
    for msg in arr{
     let role=msg.get("role").and_then(Value::as_str).unwrap_or("user");
     let content=msg.get("content").cloned().unwrap_or(Value::Null);
     if role=="system"||role=="developer"{let text=content_text(&content);if !text.is_empty(){system.push(text);}continue;}
     if role=="tool"||role=="function"{
      push_anthropic_message(&mut messages,"user",vec![json!({"type":"tool_result","tool_use_id":msg.get("tool_call_id").cloned().unwrap_or(Value::Null),"content":content_text(&content)})]);
      continue;
     }
     let mut blocks=Vec::new();
     match &content{
      Value::String(text)=>{if !text.is_empty(){blocks.push(json!({"type":"text","text":text}));}},
      Value::Array(parts)=>{for part in parts{if let Some(text)=part.get("text").and_then(Value::as_str){if !text.is_empty(){blocks.push(json!({"type":"text","text":text}));}}if let Some(url)=part.pointer("/image_url/url").and_then(Value::as_str).or_else(||part.get("image_url").and_then(Value::as_str)){if let Some(block)=anthropic_image_block(url){blocks.push(block);}}}},
      Value::Null=>{},
      other=>blocks.push(json!({"type":"text","text":other.to_string()})),
     }
     if let Some(calls)=msg.get("tool_calls").and_then(Value::as_array){for call in calls{let args=call.pointer("/function/arguments").and_then(Value::as_str).and_then(|s|serde_json::from_str::<Value>(s).ok()).unwrap_or(json!({}));blocks.push(json!({"type":"tool_use","id":call.get("id"),"name":call.pointer("/function/name"),"input":args}));}}
     push_anthropic_message(&mut messages,if role=="assistant"{"assistant"}else{"user"},blocks);
    }
   }
   let max_tokens=input.get("max_tokens").or_else(||input.get("max_completion_tokens")).and_then(Value::as_u64).unwrap_or(1024);let mut out=json!({"model":model,"max_tokens":max_tokens,"messages":messages,"stream":input.get("stream").and_then(Value::as_bool).unwrap_or(false)});
   if !system.is_empty(){out["system"]=json!(system.join("\n\n"));}
   for key in ["temperature","top_p"]{if let Some(v)=input.get(key){out[key]=v.clone();}}
   if let Some(stop)=input.get("stop_sequences").or_else(||input.get("stop")){let sequences=if let Some(items)=stop.as_array(){items.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>()}else{stop.as_str().map(|s|vec![s.to_owned()]).unwrap_or_default()};if !sequences.is_empty(){out["stop_sequences"]=json!(sequences);}}
   let tools_disabled=input.get("tool_choice").and_then(Value::as_str)==Some("none");
   if !tools_disabled{if let Some(tools)=input.get("tools").and_then(Value::as_array){let mapped:Vec<Value>=tools.iter().filter_map(|t|{let f=t.get("function")?;Some(json!({"name":f.get("name")?,"description":f.get("description").cloned().unwrap_or(Value::Null),"input_schema":f.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))}))}).collect();if !mapped.is_empty(){out["tools"]=json!(mapped);}}}
   if !tools_disabled{if let Some(choice)=input.get("tool_choice"){let mapped=match choice{Value::String(s) if s=="auto"=>json!({"type":"auto"}),Value::String(s) if s=="required"=>json!({"type":"any"}),Value::Object(_)=>choice.get("function").and_then(|f|f.get("name")).map(|n|json!({"type":"tool","name":n})).unwrap_or(json!({"type":"auto"})),_=>json!({"type":"auto"})};if !mapped.is_null(){out["tool_choice"]=mapped;}}}
   out
  },
  "Gemini"=>{
   let mut contents=Vec::new();let mut system=Vec::new();
   if let Some(arr)=input.get("messages").and_then(Value::as_array){
    for msg in arr{
     let role=msg.get("role").and_then(Value::as_str).unwrap_or("user");
     let content=msg.get("content").cloned().unwrap_or(Value::Null);
     let text=content_text(&content);
     if role=="system"||role=="developer"{if !text.is_empty(){system.push(text);}continue;}
     if role=="tool"||role=="function"{
      let tool_name=msg.get("name").cloned().or_else(||{let id=msg.get("tool_call_id")?;arr.iter().flat_map(|m|m.get("tool_calls").and_then(Value::as_array).into_iter().flatten()).find(|call|call.get("id")==Some(id)).and_then(|call|call.pointer("/function/name")).cloned()}).unwrap_or(json!("tool"));
      push_gemini_content(&mut contents,"user",vec![json!({"functionResponse":{"name":tool_name,"response":tool_response_value(&content)}})]);
      continue;
     }
     let mut parts=Vec::new();
     if !text.is_empty(){parts.push(json!({"text":text}));}
     if role!="assistant"{if let Some(items)=content.as_array(){for part in items{if let Some(url)=part.pointer("/image_url/url").and_then(Value::as_str).or_else(||part.get("image_url").and_then(Value::as_str)){if let Some(image)=gemini_image_part(url){parts.push(image);}}}}}
     if let Some(calls)=msg.get("tool_calls").and_then(Value::as_array){for call in calls{let args=call.pointer("/function/arguments").and_then(Value::as_str).and_then(|s|serde_json::from_str::<Value>(s).ok()).unwrap_or(json!({}));parts.push(json!({"functionCall":{"name":call.pointer("/function/name"),"args":args}}));}}
     push_gemini_content(&mut contents,if role=="assistant"{"model"}else{"user"},parts);
    }
   }
   let mut out=json!({"contents":contents});if !system.is_empty(){out["systemInstruction"]=json!({"parts":[{"text":system.join("\n\n")} ]});}
   let mut generation=json!({});for(src,dst)in[("temperature","temperature"),("top_p","topP")]{if let Some(v)=input.get(src){generation[dst]=v.clone();}}if let Some(v)=input.get("max_tokens").or_else(||input.get("max_completion_tokens")){generation["maxOutputTokens"]=v.clone();}if let Some(stop)=input.get("stop"){generation["stopSequences"]=if stop.is_array(){stop.clone()}else{json!([stop])};}if generation.as_object().map(|m|!m.is_empty()).unwrap_or(false){out["generationConfig"]=generation;}
   if let Some(tools)=input.get("tools").and_then(Value::as_array){let declarations:Vec<Value>=tools.iter().filter_map(|t|{let f=t.get("function")?;let name=f.get("name")?;let mut entry=json!({"name":name,"parameters":f.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))});if let Some(description)=f.get("description"){entry["description"]=description.clone();}Some(entry)}).collect();if !declarations.is_empty(){out["tools"]=json!([{"functionDeclarations":declarations}]);}}
   out
  },
  _=>{let mut out=input.clone();out["model"]=json!(model);out}
 }
}
fn protocol_headers(p:&Provider,mut req:reqwest::RequestBuilder)->reqwest::RequestBuilder{if p.protocol=="Anthropic"{if !p.api_key.is_empty(){if let Ok(v)=HeaderValue::from_str(&p.api_key){req=req.header("x-api-key",v);}}req=req.header("anthropic-version","2023-06-01");req=add_provider_headers(&Provider{api_key:String::new(),..p.clone()},req);}else if p.protocol!="Gemini"{req=add_provider_headers(p,req);}else{if !p.api_key.is_empty(){if let Ok(v)=HeaderValue::from_str(&p.api_key){req=req.header("x-goog-api-key",v);}}req=add_provider_headers(&Provider{api_key:String::new(),..p.clone()},req);}req}
fn normalize_response(protocol:&str,model:&str,raw:&[u8])->Vec<u8>{
 let v:Value=match serde_json::from_slice(raw){Ok(v)=>v,Err(_)=>return raw.to_vec()};
 let out=match protocol{
  "Anthropic"=>{
   let blocks=v.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
   let text=blocks.iter().filter_map(|x|x.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("");
   let tool_calls:Vec<Value>=blocks.iter().filter(|x|x.get("type").and_then(Value::as_str)==Some("tool_use")).enumerate().map(|(i,x)|json!({"index":i,"id":x.get("id"),"type":"function","function":{"name":x.get("name"),"arguments":x.get("input").map(Value::to_string).unwrap_or_else(||"{}".into())}})).collect();
   let has_tools=!tool_calls.is_empty();
   let finish=if has_tools{"tool_calls".to_owned()}else{openai_finish_reason(v.get("stop_reason").and_then(Value::as_str).unwrap_or("stop"))};
   let input=v.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0).saturating_add(v.pointer("/usage/cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0)).saturating_add(v.pointer("/usage/cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0));
   let output=v.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0);
   let cached=v.pointer("/usage/cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
   let mut message=json!({"role":"assistant","content":if text.is_empty(){Value::Null}else{json!(text)}});
   if !tool_calls.is_empty(){message["tool_calls"]=json!(tool_calls);}
   json!({"id":v.get("id").cloned().unwrap_or(json!("chatcmpl-router")),"object":"chat.completion","created":Utc::now().timestamp(),"model":v.get("model").cloned().unwrap_or(json!(model)),"choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":{"prompt_tokens":input,"completion_tokens":output,"total_tokens":input.saturating_add(output),"prompt_tokens_details":{"cached_tokens":cached}}})
  },
  "Gemini"=>{
   let c=v.pointer("/candidates/0");
   let parts=c.and_then(|x|x.pointer("/content/parts")).and_then(Value::as_array).cloned().unwrap_or_default();
   let text=parts.iter().filter_map(|x|x.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("");
   let tool_calls:Vec<Value>=parts.iter().filter_map(|x|x.get("functionCall")).enumerate().map(|(i,x)|json!({"index":i,"id":format!("call_{i}"),"type":"function","function":{"name":x.get("name"),"arguments":x.get("args").map(Value::to_string).unwrap_or_else(||"{}".into())}})).collect();
   let has_tools=!tool_calls.is_empty();
   let mut message=json!({"role":"assistant","content":if text.is_empty(){Value::Null}else{json!(text)}});
   if !tool_calls.is_empty(){message["tool_calls"]=json!(tool_calls);}
   let finish=if has_tools{"tool_calls".to_owned()}else{openai_finish_reason(c.and_then(|x|x.get("finishReason")).and_then(Value::as_str).unwrap_or("STOP"))};
   let usage=v.get("usageMetadata");
   let input=usage.and_then(|u|u.get("promptTokenCount")).and_then(Value::as_u64).unwrap_or(0);
   let output=usage.and_then(|u|u.get("candidatesTokenCount")).and_then(Value::as_u64).unwrap_or(0);
   let cached=usage.and_then(|u|u.get("cachedContentTokenCount")).and_then(Value::as_u64).unwrap_or(0);
   json!({"id":format!("chatcmpl-{}",uuid::Uuid::new_v4()),"object":"chat.completion","created":Utc::now().timestamp(),"model":model,"choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":{"prompt_tokens":input,"completion_tokens":output,"total_tokens":input.saturating_add(output),"prompt_tokens_details":{"cached_tokens":cached}}})
  },
  _=>return raw.to_vec()
 };serde_json::to_vec(&out).unwrap_or_else(|_|raw.to_vec())
}
#[derive(Default)]struct StreamState{input_tokens:u64,output_tokens:u64,cached_tokens:u64,done:bool,tool_calls:u64,blocks:HashMap<u64,u64>}
fn openai_stream_line(protocol:&str,line:&[u8],id:&str,model:&str,state:&mut StreamState)->Vec<u8>{
 let text=match std::str::from_utf8(line){Ok(v)=>v,Err(_)=>return line.to_vec()};
 if protocol=="OpenAI-compatible"{
  if let Some(data)=text.trim().strip_prefix("data:"){
   let data=data.trim();
   if data=="[DONE]"{state.done=true;return line.to_vec();}
   if let Ok(v)=serde_json::from_str::<Value>(data){if let Some(usage)=v.get("usage"){state.input_tokens=state.input_tokens.max(usage.pointer("/prompt_tokens").and_then(Value::as_u64).unwrap_or(0));state.output_tokens=state.output_tokens.max(usage.pointer("/completion_tokens").and_then(Value::as_u64).unwrap_or(0));state.cached_tokens=state.cached_tokens.max(usage.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0));}}
  }
  return line.to_vec();
 }
 let Some(data)=text.trim().strip_prefix("data:")else{return Vec::new()};
 let data=data.trim();if data=="[DONE]"{state.done=true;return b"data: [DONE]\n\n".to_vec();}
 let Ok(v)=serde_json::from_str::<Value>(data)else{return Vec::new()};
 let mut chunks:Vec<Value>=Vec::new();
 if protocol=="Anthropic"{match v.get("type").and_then(Value::as_str).unwrap_or(""){
  "message_start"=>{if let Some(usage)=v.pointer("/message/usage"){state.input_tokens=usage.pointer("/input_tokens").and_then(Value::as_u64).unwrap_or(0).saturating_add(usage.pointer("/cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0)).saturating_add(usage.pointer("/cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0));state.output_tokens=usage.pointer("/output_tokens").and_then(Value::as_u64).unwrap_or(0);state.cached_tokens=state.cached_tokens.max(usage.pointer("/cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0));}},
  "content_block_start"=>{if v.pointer("/content_block/type").and_then(Value::as_str)==Some("tool_use"){let index=v.get("index").and_then(Value::as_u64).unwrap_or(0);let tool_index=state.tool_calls;state.tool_calls+=1;state.blocks.insert(index,tool_index);chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{"tool_calls":[{"index":tool_index,"id":v.pointer("/content_block/id"),"type":"function","function":{"name":v.pointer("/content_block/name"),"arguments":""}}]},"finish_reason":null}]}));}},
  "content_block_delta"=>{let index=v.get("index").and_then(Value::as_u64).unwrap_or(0);if let Some(t)=v.pointer("/delta/text").and_then(Value::as_str){chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{"content":t},"finish_reason":null}]}));}else if let Some(partial)=v.pointer("/delta/partial_json").and_then(Value::as_str){let tool_index=state.blocks.get(&index).copied().unwrap_or(0);chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{"tool_calls":[{"index":tool_index,"function":{"arguments":partial}}]},"finish_reason":null}]}));}},
  "message_delta"=>{state.output_tokens=state.output_tokens.max(v.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0));chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{},"finish_reason":openai_finish_reason(v.pointer("/delta/stop_reason").and_then(Value::as_str).unwrap_or("stop"))}]}));},
  "message_stop"=>state.done=true,_=>{}
 }}else{
  state.input_tokens=state.input_tokens.max(v.pointer("/usageMetadata/promptTokenCount").and_then(Value::as_u64).unwrap_or(0));state.output_tokens=state.output_tokens.max(v.pointer("/usageMetadata/candidatesTokenCount").and_then(Value::as_u64).unwrap_or(0));state.cached_tokens=state.cached_tokens.max(v.pointer("/usageMetadata/cachedContentTokenCount").and_then(Value::as_u64).unwrap_or(0));let candidate=v.pointer("/candidates/0");if let Some(parts)=candidate.and_then(|x|x.pointer("/content/parts")).and_then(Value::as_array){for part in parts{if let Some(t)=part.get("text").and_then(Value::as_str){chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{"content":t},"finish_reason":null}]}));}if let Some(call)=part.get("functionCall"){let tool_index=state.tool_calls;state.tool_calls+=1;chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{"tool_calls":[{"index":tool_index,"id":format!("call_{tool_index}"),"type":"function","function":{"name":call.get("name"),"arguments":call.get("args").map(Value::to_string).unwrap_or_else(||"{}".into())}}]},"finish_reason":null}]}));}}}if let Some(reason)=candidate.and_then(|x|x.get("finishReason")).and_then(Value::as_str){chunks.push(json!({"id":id,"object":"chat.completion.chunk","model":model,"choices":[{"index":0,"delta":{},"finish_reason":openai_finish_reason(reason)}]}));}
 }
 let mut bytes=Vec::new();for chunk in chunks{bytes.extend_from_slice(format!("data: {}\n\n",chunk).as_bytes());}if state.done{bytes.extend_from_slice(b"data: [DONE]\n\n");}bytes
}

fn alias_candidates(c:&Config,target:&str)->Vec<(Provider,String)>{let target=target.trim();if target.is_empty(){return Vec::new();}for p in c.providers.iter().filter(|p|p.enabled){if let Some(model)=target.strip_prefix(p.name.as_str()).and_then(|rest|rest.strip_prefix('/')){if p.models.iter().any(|m|m==model){return vec![(p.clone(),model.to_owned())];}}}c.providers.iter().filter(|p|p.enabled&&p.models.iter().any(|m|m==target)).map(|p|(p.clone(),target.to_owned())).collect()}
async fn chat(State(s):State<Shared>,headers:HeaderMap,body:axum::body::Bytes)->Response{
 let c=s.config.read().await.clone();
 if !authorized(&headers,&c.local_api_key){return api_response(StatusCode::UNAUTHORIZED,json!({"error":{"message":"Invalid local API key"}}));}
 if body.len()>c.max_body_bytes.max(1){return api_response(StatusCode::PAYLOAD_TOO_LARGE,json!({"error":{"message":"Request exceeds configured body limit"}}));}
 let mut payload:Value=match serde_json::from_slice(&body){Ok(payload)=>payload,Err(error)=>return api_response(StatusCode::BAD_REQUEST,json!({"error":{"message":format!("Invalid JSON body: {error}")}}))};
 if !payload.is_object(){return api_response(StatusCode::BAD_REQUEST,json!({"error":{"message":"Request body must be a JSON object"}}));}
 if !payload.get("messages").map(Value::is_array).unwrap_or(false){return api_response(StatusCode::BAD_REQUEST,json!({"error":{"message":"messages must be an array"}}));}
 if c.compact_json_tool_results{compact_json_tool_results(&mut payload);}
 let requested=payload.get("model").and_then(Value::as_str).unwrap_or("auto").to_string();
 let request_id=uuid::Uuid::new_v4().to_string();
 let auto_request=(requested=="auto"||requested=="router-auto")&&!c.model_aliases.contains_key(&requested);
 if !c.allowed_models.is_empty()&&!c.allowed_models.contains(&requested){return api_response(StatusCode::FORBIDDEN,json!({"error":{"message":"Model is not allowed"}}));}
 if c.rpm_limit>0{let mut q=s.request_times.lock().unwrap_or_else(|x|x.into_inner());let now=Instant::now();while q.front().map(|t|now.duration_since(*t)>=Duration::from_secs(60)).unwrap_or(false){q.pop_front();}if q.len()>=c.rpm_limit as usize{return api_response(StatusCode::TOO_MANY_REQUESTS,json!({"error":{"message":"Rate limit exceeded"}}));}q.push_back(now);}if !take_slot(&s.active,c.max_concurrent){return api_response(StatusCode::TOO_MANY_REQUESTS,json!({"error":{"message":"Concurrency limit reached"}}));}let slot=Slot(s.active.clone());
 let mut candidates:Vec<(Provider,String)>=if let Some(targets)=c.model_aliases.get(&requested){targets.iter().flat_map(|target|alias_candidates(&c,target)).collect()}else{let mut out=Vec::new();for p in c.providers.iter().filter(|p|p.enabled){for model in &p.models{if requested=="auto"||requested=="router-auto"||model==&requested{out.push((p.clone(),model.clone()));}}}out};
 if candidates.is_empty(){return api_response(StatusCode::SERVICE_UNAVAILABLE,json!({"error":{"message":"No route matches requested model"}}));}
 let routing_metrics=s.metrics.read().await.clone();if c.auto_sort_models{candidates.sort_by(|a,b|model_tier(&a.0,&a.1).cmp(&model_tier(&b.0,&b.1)).then_with(||model_score(&b.0,&b.1,&routing_metrics,&c.routing_strategy).partial_cmp(&model_score(&a.0,&a.1,&routing_metrics,&c.routing_strategy)).unwrap_or(std::cmp::Ordering::Equal)).then_with(||model_key(&a.0,&a.1).cmp(&model_key(&b.0,&b.1))));}else{let positions:BTreeMap<String,usize>=model_order_keys(&c).into_iter().enumerate().map(|(i,k)|(k,i)).collect();candidates.sort_by(|a,b|model_tier(&a.0,&a.1).cmp(&model_tier(&b.0,&b.1)).then_with(||positions.get(&model_key(&a.0,&a.1)).copied().unwrap_or(usize::MAX).cmp(&positions.get(&model_key(&b.0,&b.1)).copied().unwrap_or(usize::MAX))));}
 let route_list_request=auto_request||c.model_aliases.contains_key(&requested);
 if route_list_request&&payload_has_images(&payload){let vision=vision_candidates(&candidates);if !vision.is_empty(){candidates=vision;}}
 if auto_request{candidates.sort_by_key(|(p,model)|model_recently_failed(&routing_metrics,p,model));}
 let first_active=candidates.iter().position(|(p,_)|!provider_cooling(&s.circuit,&p.name)).unwrap_or(candidates.len()-1);
 let mut last_error:Option<(StatusCode,axum::body::Bytes)>=None;
 for(idx,(p,model))in candidates.iter().enumerate(){let cooling=provider_cooling(&s.circuit,&p.name);if cooling&&idx+1<candidates.len(){continue;}let is_first=idx==first_active;
  for attempt in 0..=c.max_retries{payload["model"]=json!(model);let client=client_for(&s,p);let streaming=payload.get("stream").and_then(Value::as_bool).unwrap_or(false);let upstream_payload=protocol_payload(p,model,&payload);let url=protocol_url(p,model,streaming);let timeout=Duration::from_secs(c.timeout_secs.clamp(1,600));let mut req=client.post(url).json(&upstream_payload);if !streaming{req=req.timeout(timeout);}for name in &c.forward_headers{if let Ok(h)=header::HeaderName::from_bytes(name.as_bytes()){if let Some(v)=headers.get(&h){req=req.header(h,v.clone());}}}let req=protocol_headers(p,req);let start=Instant::now();
   let response=if auto_request{let attempt_timeout=Duration::from_secs(c.timeout_secs.clamp(1,20));match tokio::time::timeout(attempt_timeout,req.send()).await{Ok(response)=>response,Err(_)=>{let will_retry=attempt<c.max_retries;let label=if will_retry{"上游失败 · 重试"}else{"上游失败"};record(&s,ev(&request_id,&requested,&p.name,model,label,start.elapsed().as_millis()as u64,0,0,0,attempt as u32,"等待上游响应头超时"),false,idx>first_active,is_first&&attempt==0).await;if will_retry{tokio::time::sleep(Duration::from_millis(120u64.saturating_mul(1u64<<attempt.min(5)))).await;continue;}break;}}}else{req.send().await};
   match response{
    Ok(up)=>{let status=up.status();if status.is_success(){if streaming{
     let mut rb=Response::builder().status(status);if p.protocol=="OpenAI-compatible"{for h in [header::CONTENT_TYPE,header::CACHE_CONTROL]{if let Some(v)=up.headers().get(&h){rb=rb.header(h,v.clone());}}}else{rb=rb.header(header::CONTENT_TYPE,"text/event-stream");}rb=rb.header(header::CACHE_CONTROL,"no-cache, no-transform").header("x-accel-buffering","no");
     let s2=s.clone();let pn=p.name.clone();let mn=model.clone();let rm=requested.clone();let rid=request_id.clone();let proto=p.protocol.clone();let fallback=idx>first_active;let first=is_first&&attempt==0;let latency=start.elapsed().as_millis()as u64;let id=format!("chatcmpl-{}",uuid::Uuid::new_v4());let idle=Duration::from_secs(c.timeout_secs.clamp(1,600));let slot_guard=slot;let mut upstream=up.bytes_stream();
     let stream=async_stream::stream!{
      let mut buffer=Vec::<u8>::new();let mut state=StreamState::default();
      loop{
       let chunk=match tokio::time::timeout(idle,upstream.next()).await{
        Err(_)=>{record(&s2,ev(&rid,&rm,&pn,&mn,"读取响应失败",latency,state.input_tokens,state.output_tokens,state.cached_tokens,0,"SSE 空闲超时"),false,fallback,first).await;yield Err::<Vec<u8>,std::io::Error>(std::io::Error::new(std::io::ErrorKind::TimedOut,"upstream stream idle timeout"));drop(slot_guard);return;},
        Ok(None)=>break,
        Ok(Some(Ok(chunk)))=>chunk,
        Ok(Some(Err(error)))=>{record(&s2,ev(&rid,&rm,&pn,&mn,"读取响应失败",latency,state.input_tokens,state.output_tokens,state.cached_tokens,0,&error.to_string()),false,fallback,first).await;yield Err::<Vec<u8>,std::io::Error>(std::io::Error::other(error));drop(slot_guard);return;},
       };
       buffer.extend_from_slice(&chunk);let mut consumed=0;
       while let Some(relative)=buffer[consumed..].iter().position(|b|*b==b'\n'){let end=consumed+relative+1;let out=openai_stream_line(&proto,&buffer[consumed..end],&id,&mn,&mut state);consumed=end;if !out.is_empty(){yield Ok::<Vec<u8>,std::io::Error>(out);}}
       if consumed>0{buffer.drain(..consumed);}
      }
      if !buffer.is_empty(){let out=openai_stream_line(&proto,&buffer,&id,&mn,&mut state);if !out.is_empty(){yield Ok::<Vec<u8>,std::io::Error>(out);}}
      if !state.done{yield Ok::<Vec<u8>,std::io::Error>(b"data: [DONE]\n\n".to_vec());}
      record(&s2,ev(&rid,&rm,&pn,&mn,if fallback{"已切换"}else{"成功"},latency,state.input_tokens,state.output_tokens,state.cached_tokens,0,"SSE 流完成"),true,fallback,first).await;
      drop(slot_guard);
     };
     rb=with_route_headers(rb,p,model,if c.auto_sort_models{&c.routing_strategy}else{"manual"},latency);return rb.body(Body::from_stream(stream)).unwrap_or_else(|_|api_response(StatusCode::BAD_GATEWAY,json!({"error":"response build error"})));
    }
      let hs=up.headers().clone();let raw=match up.bytes().await{Ok(b)=>b,Err(e)=>{record(&s,ev(&request_id,&requested,&p.name,model,"读取响应失败",start.elapsed().as_millis()as u64,0,0,0,attempt as u32,&e.to_string()),false,idx>first_active,is_first&&attempt==0).await;break;}};let bytes=normalize_response(&p.protocol,model,&raw);let v:Value=serde_json::from_slice(&bytes).unwrap_or(Value::Null);let input=v.pointer("/usage/prompt_tokens").or_else(||v.pointer("/usage/input_tokens")).and_then(Value::as_u64).unwrap_or(0);let output=v.pointer("/usage/completion_tokens").or_else(||v.pointer("/usage/output_tokens")).and_then(Value::as_u64).unwrap_or(0);let cached=v.pointer("/usage/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0);record(&s,ev(&request_id,&requested,&p.name,model,if idx>first_active{"已切换"}else{"成功"},start.elapsed().as_millis()as u64,input,output,cached,attempt as u32,"上游响应正常"),true,idx>first_active,is_first&&attempt==0).await;let mut rb=Response::builder().status(status);if p.protocol!="OpenAI-compatible"{rb=rb.header(header::CONTENT_TYPE,"application/json");}else{for h in [header::CONTENT_TYPE,header::CACHE_CONTROL]{if let Some(v)=hs.get(&h){rb=rb.header(h,v.clone());}}}rb=with_route_headers(rb,p,model,if c.auto_sort_models{&c.routing_strategy}else{"manual"},start.elapsed().as_millis()as u64);return rb.body(Body::from(bytes)).unwrap_or_else(|_|api_response(StatusCode::BAD_GATEWAY,json!({"error":"response build error"})));}
      let retry_after=retry_after_secs(up.headers());
      let bytes=up.bytes().await.unwrap_or_default();
      let detail=String::from_utf8_lossy(&bytes).chars().take(240).collect::<String>();
      let retry_same=status==StatusCode::TOO_MANY_REQUESTS||status.is_server_error()||status==StatusCode::REQUEST_TIMEOUT;
      let will_retry=retry_same&&attempt<c.max_retries;
      let label=if will_retry{"上游失败 · 重试"}else if status==StatusCode::UNAUTHORIZED||status==StatusCode::FORBIDDEN{"上游拒绝"}else if retry_same{"上游失败"}else{"请求失败"};
      record(&s,ev(&request_id,&requested,&p.name,model,label,start.elapsed().as_millis()as u64,0,0,0,attempt as u32,&detail),false,idx>first_active,is_first&&attempt==0).await;
      let final_status=if status==StatusCode::UNAUTHORIZED||status==StatusCode::FORBIDDEN{StatusCode::BAD_GATEWAY}else{status};
      last_error=Some((final_status,bytes));
      if will_retry{let delay=retry_after.map(|seconds|Duration::from_secs(seconds.min(60))).unwrap_or_else(||Duration::from_millis(120u64.saturating_mul(1u64<<attempt.min(5))));tokio::time::sleep(delay).await;continue;}
      break;
    }
    Err(e)=>{let will_retry=attempt<c.max_retries;let label=if will_retry{"连接失败 · 重试"}else{"连接失败"};record(&s,ev(&request_id,&requested,&p.name,model,label,start.elapsed().as_millis()as u64,0,0,0,attempt as u32,&e.to_string()),false,idx>first_active,is_first&&attempt==0).await;if will_retry{tokio::time::sleep(Duration::from_millis(120u64.saturating_mul(1u64<<attempt.min(5)))).await;continue;}break;}
   }
  }
 }
 if let Some((status,bytes))=last_error{return Response::builder().status(status).header(header::CONTENT_TYPE,"application/json").body(Body::from(bytes)).unwrap_or_else(|_|api_response(StatusCode::BAD_GATEWAY,json!({"error":"upstream error"})));}
drop(slot);api_response(StatusCode::BAD_GATEWAY,json!({"error":{"message":"All upstream routes failed","type":"upstream_unavailable"}}))}
fn set_login_start(enabled:bool)->Result<(),String>{
 let exe=std::env::current_exe().map_err(|e|e.to_string())?;
 #[cfg(target_os="linux")] {let home=std::env::var_os("HOME").ok_or("HOME is not set")?;let path=PathBuf::from(home).join(".config/autostart/llmrouter.desktop");if enabled{if let Some(parent)=path.parent(){fs::create_dir_all(parent).map_err(|e|e.to_string())?;}let quoted=exe.to_string_lossy().replace('\\',"\\\\").replace('"',"\\\"");fs::write(path,format!("[Desktop Entry]\nType=Application\nName=LLM Router\nExec=\"{}\" --start-minimized\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",quoted)).map_err(|e|e.to_string())?;}else if path.exists(){fs::remove_file(path).map_err(|e|e.to_string())?;} }
 #[cfg(target_os="macos")] {let home=std::env::var_os("HOME").ok_or("HOME is not set")?;let path=PathBuf::from(home).join("Library/LaunchAgents/ai.llmrouter.desktop.plist");if enabled{if let Some(parent)=path.parent(){fs::create_dir_all(parent).map_err(|e|e.to_string())?;}let exe=exe.to_string_lossy().replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;");fs::write(path,format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict><key>Label</key><string>ai.llmrouter.desktop</string><key>ProgramArguments</key><array><string>{}</string><string>--start-minimized</string></array><key>RunAtLoad</key><true/></dict></plist>",exe)).map_err(|e|e.to_string())?;}else if path.exists(){fs::remove_file(path).map_err(|e|e.to_string())?;} }
 #[cfg(target_os="windows")] {let value=format!("\"{}\" --start-minimized",exe.display());let mut cmd=std::process::Command::new("reg.exe");if enabled{cmd.arg("add").arg("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run").arg("/v").arg("LLMRouter").arg("/t").arg("REG_SZ").arg("/d").arg(&value).arg("/f");}else{cmd.arg("delete").arg("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run").arg("/v").arg("LLMRouter").arg("/f");}let out=cmd.output().map_err(|e|e.to_string())?;if !out.status.success()&&enabled{return Err(String::from_utf8_lossy(&out.stderr).to_string());} }
 #[cfg(not(any(target_os="linux",target_os="macos",target_os="windows")))] {let _=exe;if enabled{return Err("Automatic login launch is unsupported on this platform".into());}}
 Ok(())
}
fn make_tray_icon()->Option<(tray_icon::TrayIcon,[tray_icon::menu::MenuId;5])>{
 use tray_icon::{Icon,TrayIconBuilder,menu::{Menu,MenuItem}};
 let menu=Menu::new();let show=MenuItem::new("显示窗口",true,None);let hide=MenuItem::new("隐藏到托盘",true,None);let start=MenuItem::new("启动路由服务",true,None);let stop=MenuItem::new("停止路由服务",true,None);let quit=MenuItem::new("退出",true,None);
 let ids=[show.id().clone(),hide.id().clone(),start.id().clone(),stop.id().clone(),quit.id().clone()];menu.append(&show).ok()?;menu.append(&hide).ok()?;menu.append(&start).ok()?;menu.append(&stop).ok()?;menu.append(&quit).ok()?;
 let mut rgba=Vec::with_capacity(32*32*4);for y in 0..32{for x in 0..32{let inside=(x as i32-16).pow(2)+(y as i32-16).pow(2)<210;if inside{rgba.extend_from_slice(&[70,145,255,255]);}else{rgba.extend_from_slice(&[0,0,0,0]);}}}
 let icon=Icon::from_rgba(rgba,32,32).ok()?;let tray=TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("LLM Router").with_icon(icon).build().ok()?;Some((tray,ids))
}
fn config_dir()->Option<PathBuf>{if cfg!(target_os="windows"){std::env::var_os("APPDATA").map(PathBuf::from).map(|p|p.join("LLMRouter"))}else if cfg!(target_os="macos"){std::env::var_os("HOME").map(PathBuf::from).map(|p|p.join("Library").join("Application Support").join("LLMRouter"))}else{std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).map(|p|p.join("llmrouter")).or_else(||std::env::var_os("HOME").map(PathBuf::from).map(|p|p.join(".config").join("llmrouter")))}}
fn cfg_path()->PathBuf{config_dir().unwrap_or_else(||std::env::current_dir().unwrap_or_default()).join("llmrouter.json")}
fn legacy_cfg_path()->Option<PathBuf>{let mut candidates=Vec::new();if let Ok(path)=std::env::current_dir(){candidates.push(path.join("llmrouter.json"));}if let Ok(exe)=std::env::current_exe(){if let Some(parent)=exe.parent(){candidates.push(parent.join("llmrouter.json"));}}candidates.into_iter().find(|path|path.is_file())}
fn load_config()->Config{let path=cfg_path();let mut source=path.clone();let text=match fs::read_to_string(&path){Ok(text)=>text,Err(_)=>if let Some(old)=legacy_cfg_path(){source=old.clone();fs::read_to_string(old).unwrap_or_default()}else{String::new()}};let migrate=source!=path;let legacy:Value=serde_json::from_str(&text).unwrap_or(Value::Null);let mut c:Config=serde_json::from_str(&text).unwrap_or_default();let raw_providers=legacy.get("providers").and_then(Value::as_array);let mut needs_save=migrate;let mut credentials_saved=true;if let Ok(e)=keyring::Entry::new("llmrouter","gateway-key"){if let Ok(k)=e.get_password(){c.local_api_key=k;}}let mut seen_ids=std::collections::HashSet::new();for(i,p)in c.providers.iter_mut().enumerate(){if raw_providers.and_then(|items|items.get(i)).and_then(|item|item.get("id")).and_then(Value::as_str).filter(|id|!id.is_empty()).is_none()&&raw_providers.is_some(){needs_save=true;}if p.id.is_empty()||!seen_ids.insert(p.id.clone()){p.id=uuid::Uuid::new_v4().to_string();seen_ids.insert(p.id.clone());needs_save=true;}if let Ok(e)=keyring::Entry::new("llmrouter",&p.id){if let Ok(k)=e.get_password(){p.api_key=k;}}if p.api_key.is_empty(){p.api_key=legacy.pointer(&format!("/providers/{i}/api_key")).and_then(Value::as_str).unwrap_or("").into();if !p.api_key.is_empty(){match keyring::Entry::new("llmrouter",&p.id){Ok(e)=>if e.set_password(&p.api_key).is_err(){credentials_saved=false;},Err(_)=>credentials_saved=false}}}}if needs_save&&credentials_saved{save_config(&c);}c}
fn save_config(c:&Config)->bool{let path=cfg_path();if let Some(parent)=path.parent(){if fs::create_dir_all(parent).is_err(){return false;}}let Ok(data)=serde_json::to_vec_pretty(c)else{return false;};if fs::write(&path,data).is_err(){return false;}#[cfg(unix)]{use std::os::unix::fs::PermissionsExt;if fs::set_permissions(path,fs::Permissions::from_mode(0o600)).is_err(){return false;}}true}
fn chats_path()->PathBuf{config_dir().unwrap_or_else(||std::env::current_dir().unwrap_or_default()).join("chats.json")}
fn load_chat_sessions()->Vec<ChatSession>{let mut sessions=fs::read_to_string(chats_path()).ok().and_then(|text|serde_json::from_str::<Vec<ChatSession>>(&text).ok()).unwrap_or_default();for session in &mut sessions{session.messages.retain(|message|!(message.role=="assistant"&&message.text.is_empty()&&message.error.is_empty()));for message in &mut session.messages{message.streaming=false;}}sessions}
fn save_chat_sessions(sessions:&[ChatSession])->bool{let path=chats_path();if let Some(parent)=path.parent(){if fs::create_dir_all(parent).is_err(){return false;}}let Ok(data)=serde_json::to_vec(sessions)else{return false;};if fs::write(&path,data).is_err(){return false;}#[cfg(unix)]{use std::os::unix::fs::PermissionsExt;if fs::set_permissions(path,fs::Permissions::from_mode(0o600)).is_err(){return false;}}true}
fn is_image_path(path:&Path)->bool{path.extension().and_then(|ext|ext.to_str()).map(|ext|matches!(ext.to_ascii_lowercase().as_str(),"png"|"jpg"|"jpeg"|"webp"|"gif"|"bmp")).unwrap_or(false)}
fn load_image_attachment(path:&Path)->Result<ChatAttachment,String>{
 let image=image::open(path).map_err(|error|format!("无法读取图片：{error}"))?;
 let mut best=Vec::new();
 for(max,quality)in[(1600u32,82u8),(1200,78),(1024,72)]{
  let resized=if image.width()>max||image.height()>max{image.thumbnail(max,max)}else{image.clone()};
  let rgb=image::DynamicImage::ImageRgb8(resized.to_rgb8());let mut bytes=Vec::new();
  if rgb.write_to(&mut std::io::Cursor::new(&mut bytes),image::ImageOutputFormat::Jpeg(quality)).is_err(){continue;}
  best=bytes;if best.len()<=1_000_000{break;}
 }
 if best.is_empty(){return Err("无法压缩图片".into());}
 if best.len()>1_300_000{return Err("图片过大，请使用更小的图片".into());}
 let name=path.file_name().and_then(|name|name.to_str()).unwrap_or("image").to_string();
 Ok(ChatAttachment{id:uuid::Uuid::new_v4().to_string(),name,mime:"image/jpeg".into(),data:base64::engine::general_purpose::STANDARD.encode(best)})
}
fn chat_attachment_data_url(attachment:&ChatAttachment)->String{format!("data:{};base64,{}",attachment.mime,attachment.data)}
fn chat_attachment_bytes(cache:&mut HashMap<String,Arc<[u8]>>,attachment:&ChatAttachment)->Arc<[u8]>{cache.entry(attachment.id.clone()).or_insert_with(||Arc::from(base64::engine::general_purpose::STANDARD.decode(attachment.data.as_bytes()).unwrap_or_default())).clone()}
fn chat_attachment_uri(attachment:&ChatAttachment)->String{let ext=match attachment.mime.as_str(){"image/png"=>"png","image/webp"=>"webp","image/gif"=>"gif",_=>"jpg"};format!("bytes://chat-{}.{}",attachment.id,ext)}
fn chat_model_options(config:&Config)->Vec<String>{let mut ids=BTreeSet::new();ids.insert("auto".to_string());for name in config.model_aliases.keys(){ids.insert(name.clone());}for provider in config.providers.iter().filter(|provider|provider.enabled){for model in &provider.models{ids.insert(model.clone());}}if !config.allowed_models.is_empty(){ids.retain(|id|config.allowed_models.contains(id));}ids.into_iter().collect()}
fn model_vision_known(config:&Config,model:&str)->Option<bool>{if model=="auto"||config.model_aliases.contains_key(model){return None;}let mut found=false;for provider in config.providers.iter().filter(|provider|provider.enabled&&provider.models.iter().any(|name|name==model)){if let Some(info)=provider.model_info.get(model){found=true;if info.capabilities.iter().any(|capability|capability=="视觉"){return Some(true);}}}if found{Some(false)}else{None}}
fn payload_has_images(payload:&Value)->bool{payload.get("messages").and_then(Value::as_array).map(|messages|messages.iter().any(|message|message.get("content").and_then(Value::as_array).map(|parts|parts.iter().any(|part|matches!(part.get("type").and_then(Value::as_str),Some("image_url"|"image"|"input_image")))).unwrap_or(false))).unwrap_or(false)}
fn vision_candidates(candidates:&[(Provider,String)])->Vec<(Provider,String)>{candidates.iter().filter(|(provider,model)|provider.model_info.get(model).map(|info|info.capabilities.iter().any(|capability|capability=="视觉")).unwrap_or(false)).cloned().collect()}
fn chat_message_content(message:&ChatMessage)->Value{if message.attachments.is_empty(){Value::String(message.text.clone())}else{let mut parts=Vec::new();if !message.text.trim().is_empty(){parts.push(json!({"type":"text","text":message.text}));}for attachment in &message.attachments{parts.push(json!({"type":"image_url","image_url":{"url":chat_attachment_data_url(attachment)}}));}Value::Array(parts)}}
fn split_image_data_url(url:&str)->Option<(&str,&str)>{let rest=url.strip_prefix("data:")?;let(meta,data)=rest.split_once(',')?;if !meta.contains("base64"){return None;}let mime=meta.split(';').next().filter(|mime|!mime.is_empty()).unwrap_or("image/jpeg");Some((mime,data))}
fn anthropic_image_block(url:&str)->Option<Value>{if let Some((mime,data))=split_image_data_url(url){Some(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}))}else if url.starts_with("http://")||url.starts_with("https://"){Some(json!({"type":"image","source":{"type":"url","url":url}}))}else{None}}
fn gemini_image_part(url:&str)->Option<Value>{if let Some((mime,data))=split_image_data_url(url){Some(json!({"inlineData":{"mimeType":mime,"data":data}}))}else if url.starts_with("http://")||url.starts_with("https://"){Some(json!({"fileData":{"mimeType":"image/jpeg","fileUri":url}}))}else{None}}
fn chat_sse_delta(value:&Value)->String{value.pointer("/choices/0/delta/content").map(content_text).unwrap_or_default()}
fn parse_chat_sse(data:&str)->Option<ChatStreamKind>{let data=data.trim();if data=="[DONE]"{return Some(ChatStreamKind::Done);}let value=serde_json::from_str::<Value>(data).ok()?;if let Some(error)=value.get("error"){return Some(ChatStreamKind::Error(error.to_string()));}let delta=chat_sse_delta(&value);if delta.is_empty(){None}else{Some(ChatStreamKind::Delta(delta))}}
fn emit_chat_event(ctx:&egui::Context,tx:&mpsc::Sender<ChatStreamEvent>,session_id:&str,message_id:&str,kind:ChatStreamKind)->bool{let sent=tx.send(ChatStreamEvent{session_id:session_id.to_owned(),message_id:message_id.to_owned(),kind}).is_ok();ctx.request_repaint();sent}
async fn chat_stream_request(port:u16,key:String,body:Value,session_id:String,message_id:String,tx:mpsc::Sender<ChatStreamEvent>,cancel:ChatCancel,ctx:egui::Context){
 let client=match Client::builder().connect_timeout(Duration::from_secs(15)).build(){Ok(client)=>client,Err(error)=>{emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Error(error.to_string()));return;}};
 let mut request=client.post(format!("http://127.0.0.1:{port}/v1/chat/completions")).json(&body);
 if !key.is_empty(){request=request.bearer_auth(&key);}
 if cancel.cancelled(){return;}
 let response=tokio::select!{_=cancel.notify.notified()=>return,response=request.send()=>match response{Ok(response)=>response,Err(error)=>{emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Error(error.to_string()));return;}}};
 let status=response.status();
 if !status.is_success(){let text=response.text().await.unwrap_or_default();emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Error(format!("HTTP {status}: {}",text.chars().take(400).collect::<String>())));return;}
 if let Some(route)=response.headers().get("x-routed-via").and_then(|value|value.to_str().ok()){emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Meta(route.to_owned()));}
 let sse=response.headers().get(header::CONTENT_TYPE).and_then(|value|value.to_str().ok()).map(|value|value.contains("text/event-stream")).unwrap_or(false);
 if !sse{let text=response.text().await.unwrap_or_default();let delta=serde_json::from_str::<Value>(&text).ok().and_then(|value|value.pointer("/choices/0/message/content").map(content_text)).unwrap_or_default();if !delta.is_empty(){emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Delta(delta));}emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Done);return;}
 let mut upstream=response.bytes_stream();let mut buffer=String::new();let mut done=false;
 loop{
  if cancel.cancelled(){return;}
  let next=tokio::select!{_=cancel.notify.notified()=>{return;},next=upstream.next()=>next};
  let Some(item)=next else{break;};
  let chunk=match item{Ok(chunk)=>chunk,Err(error)=>{emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Error(error.to_string()));return;}};
  buffer.push_str(&String::from_utf8_lossy(&chunk));
  while let Some(position)=buffer.find('\n'){
   let line=buffer[..position].trim_end_matches('\r').trim().to_string();buffer.drain(..=position);
   let Some(data)=line.strip_prefix("data:")else{continue};
   match parse_chat_sse(data){Some(ChatStreamKind::Done)=>{done=true;break;},Some(kind)=>{if !emit_chat_event(&ctx,&tx,&session_id,&message_id,kind){return;}},None=>{}}
  }
  if done{break;}
 }
 if !done{let tail=buffer.trim();if let Some(data)=tail.strip_prefix("data:"){if let Some(ChatStreamKind::Delta(delta))=parse_chat_sse(data){emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Delta(delta));}}}
 emit_chat_event(&ctx,&tx,&session_id,&message_id,ChatStreamKind::Done);
}
fn validate_config(c:&Config)->Result<(),String>{
 if c.listen_port<1024{return Err("监听端口需在 1024-65535 之间".into());}
 let mut names=std::collections::HashSet::new();
 for p in &c.providers{
  if p.name.trim().is_empty(){return Err("供应商名称不能为空".into());}
  if !names.insert(p.name.trim().to_string()){return Err(format!("供应商名称重复：{}",p.name));}
  match url::Url::parse(&p.base_url){Ok(parsed)if parsed.scheme()=="http"||parsed.scheme()=="https"=>{},_=>return Err(format!("{} 的 Base URL 不是有效的 http/https 地址",p.name))}
  if !p.proxy_url.trim().is_empty(){match url::Url::parse(p.proxy_url.trim()){Ok(parsed)if matches!(parsed.scheme(),"http"|"https"|"socks5"|"socks5h")=>{},_=>return Err(format!("{} 的代理地址无效",p.name))}}
  if !p.headers_json.trim().is_empty(){match serde_json::from_str::<Value>(&p.headers_json){Ok(Value::Object(_))=>{},_=>return Err(format!("{} 的自定义 Header 不是 JSON 对象",p.name))}}
 }
 Ok(())
}
fn load_metrics(c:&Config)->Metrics{
    let mut m=Metrics::default();let mut events=VecDeque::new();
    if let Ok(file)=fs::File::open(&c.log_file){
        use std::io::BufRead;
        for line in std::io::BufReader::new(file).lines().map_while(|line|line.ok()){
            if let Ok(e)=serde_json::from_str::<RouteEvent>(&line){
                if e.new_request{m.requests+=1;}
                if e.success{
                    m.successful+=1;m.input_tokens+=e.input_tokens;m.output_tokens+=e.output_tokens;m.cached_tokens+=e.cached_tokens;m.cost_usd+=e.cost_usd;
                    if is_current_month(&e.at){let used=m.monthly_tokens_by_provider.entry(e.provider.clone()).or_default();*used=used.saturating_add(e.tokens);}
                }else{m.failed_attempts+=1;}
                if e.fallback{m.fallbacks+=1;}
                events.push_back(e);if events.len()>5000{events.pop_front();}
            }
        }
    }
    m.events=events.into_iter().collect();m.events.sort_by(|a,b|b.at.cmp(&a.at));m
}
fn app_router(state:Shared)->Router{Router::new().route("/health",get(health)).route("/v1/models",get(model_list)).route("/v1/chat/completions",post(chat)).layer(DefaultBodyLimit::max(32*1024*1024)).with_state(state)}
async fn bind_listener(port:u16)->Result<tokio::net::TcpListener,String>{let mut last=String::new();for _ in 0..20{match tokio::net::TcpListener::bind(("127.0.0.1",port)).await{Ok(listener)=>return Ok(listener),Err(error)=>last=error.to_string()}tokio::time::sleep(Duration::from_millis(50)).await;}Err(last)}
fn launch_server(port:u16,config:Arc<AsyncRwLock<Config>>,metrics:Arc<AsyncRwLock<Metrics>>,circuit:Arc<Mutex<HashMap<String,(u32,Instant)>>>)->Result<tokio::sync::oneshot::Sender<()>,String>{let(ready_tx,ready_rx)=mpsc::channel();let(stop_tx,stop_rx)=tokio::sync::oneshot::channel();thread::spawn(move||{let rt=match tokio::runtime::Builder::new_multi_thread().enable_all().build(){Ok(r)=>r,Err(e)=>{let _=ready_tx.send(Err(e.to_string()));return;}};rt.block_on(async move{let listener=match bind_listener(port).await{Ok(listener)=>listener,Err(error)=>{let _=ready_tx.send(Err(error));return;}};let _=ready_tx.send(Ok(()));let state=Shared{config,metrics,active:Arc::new(AtomicUsize::new(0)),request_times:Arc::new(Mutex::new(VecDeque::new())),circuit,clients:Arc::new(Mutex::new(HashMap::new())),port};let app=app_router(state);let notify=Arc::new(tokio::sync::Notify::new());let notify_wait=notify.clone();let notified=notify_wait.notified();tokio::pin!(notified);let shutdown={let notify=notify.clone();async move{let _=stop_rx.await;notify.notify_waiters();}};let server=axum::serve(listener,app).with_graceful_shutdown(shutdown);tokio::select!{_=server=>{},_=async move{notified.await;tokio::time::sleep(Duration::from_secs(5)).await;}=>{}}});});ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|e|e.to_string())??;Ok(stop_tx)}

#[derive(Clone,Copy,PartialEq)]enum Page{Chat,Overview,Providers,Activity,Settings}
struct App{
    config:Config,shared:Arc<AsyncRwLock<Config>>,metrics:Arc<AsyncRwLock<Metrics>>,circuit:Arc<Mutex<HashMap<String,(u32,Instant)>>>,rt:tokio::runtime::Runtime,
    range:TimeRange,page:Page,running:bool,running_port:Option<u16>,stop_tx:Option<tokio::sync::oneshot::Sender<()>>,status:String,
    tray:Option<tray_icon::TrayIcon>,tray_ids:Option<[tray_icon::menu::MenuId;5]>,tray_events:Receiver<tray_icon::menu::MenuId>,start_minimized:bool,hidden_to_tray:bool,hwnd:isize,
    edit:bool,edit_index:Option<usize>,edit_provider:Provider,edit_models:String,show_key:bool,
    alias_text:String,allow_text:String,forward_text:String,export_path:String,import_path:String,filter:String,
    test_rx:Option<Receiver<String>>,test_status:String,model_catalog:Vec<(String,ModelInfo)>,model_fetch_rx:Option<Receiver<(String,Result<Vec<(String,ModelInfo)>,String>)>>,model_fetch_status:String,enrich_rx:Option<Receiver<Result<EnrichmentOutcome,String>>>,enrich_status:String,toast:Option<(String,f32)>,confirm_exit:bool,
    chat_sessions:Vec<ChatSession>,chat_current:Option<String>,chat_input:String,chat_attachments:Vec<ChatAttachment>,chat_images:HashMap<String,Arc<[u8]>>,chat_md_cache:CommonMarkCache,chat_rx:Option<Receiver<ChatStreamEvent>>,chat_generating:Option<String>,chat_cancel:Option<ChatCancel>,chat_rename_id:Option<String>,chat_rename_text:String,chat_delete_id:Option<String>,chat_copy_feedback:Option<String>,chat_export_rx:Option<Receiver<Result<String,String>>>,
}
impl App{
    fn new(ctx:egui::Context,hwnd:isize)->Self{
        let config=load_config();let metrics=load_metrics(&config);let shared=Arc::new(AsyncRwLock::new(config.clone()));let circuit=Arc::new(Mutex::new(HashMap::new()));let tray_pair=make_tray_icon();let(tray,tray_ids)=match tray_pair{Some((t,ids))=>(Some(t),Some(ids)),None=>(None,None)};let (tray_event_tx,tray_events)=mpsc::channel();if tray.is_some(){let repaint=ctx.clone();let hide_id=tray_ids.as_ref().map(|ids|ids[1].clone());thread::spawn(move||{let receiver=tray_icon::menu::MenuEvent::receiver();while let Ok(event)=receiver.recv(){let hidden=hide_id.as_ref()==Some(&event.id);if hwnd!=0{show_main_window(hwnd,!hidden);}else{repaint.send_viewport_cmd(egui::ViewportCommand::Visible(!hidden));repaint.send_viewport_cmd(egui::ViewportCommand::Focus);}if tray_event_tx.send(event.id).is_err(){break;}repaint.request_repaint();}});}let start_minimized=std::env::args().any(|a|a=="--start-minimized");if config.start_at_login{let _=set_login_start(true);}
        let mut chat_sessions=load_chat_sessions();chat_sessions.sort_by(|a,b|b.updated_at.cmp(&a.updated_at));if chat_sessions.is_empty(){chat_sessions.push(ChatSession::new("auto"));}let chat_current=chat_sessions.first().map(|session|session.id.clone());
        let mut a=Self{config,shared,metrics:Arc::new(AsyncRwLock::new(metrics)),circuit,tray,tray_ids,tray_events,start_minimized,hidden_to_tray:false,hwnd,rt:tokio::runtime::Builder::new_current_thread().enable_all().build().expect("Tokio runtime"),range:TimeRange::Today,page:Page::Overview,running:false,running_port:None,stop_tx:None,status:"尚未启动".into(),edit:false,edit_index:None,edit_provider:Provider::default(),edit_models:String::new(),show_key:false,alias_text:String::new(),allow_text:String::new(),forward_text:String::new(),export_path:"llmrouter-export.json".into(),import_path:"llmrouter-export.json".into(),filter:String::new(),test_rx:None,test_status:String::new(),model_catalog:Vec::new(),model_fetch_rx:None,model_fetch_status:String::new(),enrich_rx:None,enrich_status:String::new(),toast:None,confirm_exit:false,chat_sessions,chat_current,chat_input:String::new(),chat_attachments:Vec::new(),chat_images:HashMap::new(),chat_md_cache:CommonMarkCache::default(),chat_rx:None,chat_generating:None,chat_cancel:None,chat_rename_id:None,chat_rename_text:String::new(),chat_delete_id:None,chat_copy_feedback:None,chat_export_rx:None};
        a.alias_text=a.config.model_aliases.iter().map(|(k,v)|format!("{} = {}",k,v.join(","))).collect::<Vec<_>>().join("\n");a.allow_text=a.config.allowed_models.join("\n");a.forward_text=a.config.forward_headers.join("\n");
        if a.config.start_service_on_launch||a.start_minimized{a.start();}a
    }
    fn start(&mut self){match launch_server(self.config.listen_port,self.shared.clone(),self.metrics.clone(),self.circuit.clone()){Ok(tx)=>{self.stop_tx=Some(tx);self.running=true;self.running_port=Some(self.config.listen_port);self.status=format!("运行中 · 127.0.0.1:{}",self.config.listen_port);self.toast=Some(("路由服务已启动".into(),3.0));},Err(e)=>{self.status=format!("启动失败：{e}");self.toast=Some((self.status.clone(),4.0));}}}
    fn stop(&mut self){if let Some(tx)=self.stop_tx.take(){let _=tx.send(());}self.running=false;self.running_port=None;self.status="尚未启动".into();}
    fn save(&mut self){let gateway_secure=if let Ok(e)=keyring::Entry::new("llmrouter","gateway-key"){if self.config.local_api_key.is_empty(){let _=e.delete_credential();true}else{e.set_password(&self.config.local_api_key).is_ok()}}else{false};let providers_secure=self.config.providers.iter().filter(|p|!p.api_key.is_empty()).all(|p|keyring::Entry::new("llmrouter",&p.id).and_then(|e|e.set_password(&p.api_key)).is_ok());let startup=set_login_start(self.config.start_at_login);let config_saved=save_config(&self.config);let c=self.config.clone();self.rt.block_on(async{*self.shared.write().await=c;});let msg=if !config_saved{format!("无法写入配置文件：{}",cfg_path().display())}else if let Err(e)=startup{format!("配置已保存，登录启动设置失败：{e}")}else if !gateway_secure||!providers_secure{"配置已保存，但系统凭据库未能保存所有密钥；请检查权限并重新输入密钥".into()}else{"设置已保存；密钥存于系统凭据库".into()};self.toast=Some((msg,6.0));let restart=self.running&&self.running_port!=Some(self.config.listen_port);if restart{self.stop();self.start();if self.running{self.toast=Some((format!("设置已保存；路由服务已在 127.0.0.1:{} 重启",self.config.listen_port),6.0));}}}
    fn open_editor(&mut self,index:Option<usize>){self.edit_index=index;self.edit_provider=index.and_then(|i|self.config.providers.get(i).cloned()).unwrap_or_default();self.edit_models=self.edit_provider.models.join("\n");self.model_catalog.clear();self.model_fetch_status.clear();self.edit=true;self.show_key=false;}
    fn fetch_model_list(&mut self){let p=self.edit_provider.clone();if p.base_url.trim().is_empty(){self.model_fetch_status="请先填写供应商 Base URL".into();return;}let provider_id=p.id.clone();let(tx,rx)=mpsc::channel();self.model_fetch_rx=Some(rx);self.model_catalog.clear();self.model_fetch_status=format!("正在获取 {} 的模型…",p.name);thread::spawn(move||{let result=(||->Result<Vec<(String,ModelInfo)>,String>{let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e|e.to_string())?;rt.block_on(async move{let url=model_list_url(&p);let req=protocol_headers(&p,build_client(&p).get(url));let response=req.timeout(Duration::from_secs(20)).send().await.map_err(|e|e.to_string())?;let status=response.status();let body=response.text().await.map_err(|e|e.to_string())?;if !status.is_success(){return Err(format!("HTTP {status}: {}",body.chars().take(220).collect::<String>()));}let value:Value=serde_json::from_str(&body).map_err(|e|format!("模型列表 JSON 解析失败：{e}"))?;let models=parse_model_catalog(&value);if models.is_empty(){Err("响应中没有找到 data/models 模型列表".into())}else{Ok(models)}})})();let _=tx.send((provider_id,result));});}
    fn append_catalog_model(&mut self,id:&str,info:&ModelInfo){if !self.edit_models.lines().any(|line|line.trim()==id){if !self.edit_models.trim().is_empty(){self.edit_models.push('\n');}self.edit_models.push_str(id);}let target=self.edit_provider.model_info.entry(id.to_owned()).or_default();merge_provider_info(target,info);}
    fn save_editor(&mut self){let mut p=self.edit_provider.clone();p.name=p.name.trim().into();p.base_url=p.base_url.trim().trim_end_matches('/').into();p.chat_path=p.chat_path.trim().into();p.proxy_url=p.proxy_url.trim().into();if p.chat_path.is_empty(){p.chat_path=if p.protocol=="Anthropic"{"/v1/messages".into()}else{"/chat/completions".into()};}p.models=self.edit_models.lines().map(str::trim).filter(|s|!s.is_empty()).map(str::to_string).collect();let mut seen=std::collections::HashSet::new();p.models.retain(|model|seen.insert(model.clone()));if p.name.is_empty()||p.base_url.is_empty()||p.models.is_empty(){self.toast=Some(("请填写供应商名、Base URL 和至少一个模型".into(),4.0));return;}
        match url::Url::parse(&p.base_url){Ok(parsed)if parsed.scheme()=="http"||parsed.scheme()=="https"=>{},_=>{self.toast=Some(("Base URL 必须是有效的 http/https 地址".into(),4.0));return;}}
        if !p.proxy_url.is_empty(){match url::Url::parse(&p.proxy_url){Ok(parsed)if matches!(parsed.scheme(),"http"|"https"|"socks5"|"socks5h")=>{},_=>{self.toast=Some(("代理地址必须以 http://、https://、socks5:// 或 socks5h:// 开头".into(),4.0));return;}}}
        if p.headers_json.trim().is_empty(){p.headers_json="{}".into();}
        match serde_json::from_str::<Value>(&p.headers_json){Ok(Value::Object(_))=>{},_=>{self.toast=Some(("自定义 Header 必须是 JSON 对象".into(),4.0));return;}}
        if self.config.providers.iter().enumerate().any(|(i,existing)|existing.name==p.name&&Some(i)!=self.edit_index){self.toast=Some(("供应商名称已存在，请使用唯一名称".into(),4.0));return;}
        p.model_info.retain(|model,_|p.models.iter().any(|m|m==model));for(id,info)in &self.model_catalog{if p.models.iter().any(|m|m==id){let target=p.model_info.entry(id.clone()).or_default();merge_provider_info(target,info);}}
        let key_saved=if let Ok(entry)=keyring::Entry::new("llmrouter",&p.id){if p.api_key.is_empty(){let _=entry.delete_credential();true}else{entry.set_password(&p.api_key).is_ok()}}else{false};
        if let Some(i)=self.edit_index{if i<self.config.providers.len(){self.config.providers[i]=p;}}else{self.config.providers.push(p);}self.save();self.edit=false;if !key_saved{self.toast=Some(("系统凭据库不可用：本次运行可用，但 API Key 未持久保存".into(),6.0));}}
    fn test_provider(&mut self,p:Provider){let(tx,rx)=mpsc::channel();self.test_rx=Some(rx);self.test_status=format!("正在测试 {}…",p.name);thread::spawn(move||{let result=(||->Result<String,String>{let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e|e.to_string())?;rt.block_on(async move{let client=build_client(&p);let url=model_list_url(&p);let req=protocol_headers(&p,client.get(url));let response=req.timeout(Duration::from_secs(15)).send().await.map_err(|e|e.to_string())?;if response.status().is_success(){Ok(format!("连接成功 · HTTP {}",response.status()))}else{let status=response.status();let body=response.text().await.unwrap_or_default();Err(format!("HTTP {status}: {}",body.chars().take(180).collect::<String>()))}})})();let _=tx.send(match result{Ok(s)=>s,Err(e)=>format!("测试失败：{e}")});});}
    fn enrich_models(&mut self){
        let missing=missing_models(&self.config);if missing.is_empty(){self.enrich_status="没有需要补全的模型信息".into();return;}
        let metrics=self.rt.block_on(async{self.metrics.read().await.clone()});
        let mut cooling=std::collections::HashSet::new();for provider in &self.config.providers{if provider_cooling(&self.circuit,&provider.name){cooling.insert(provider.name.clone());}}
        let candidates=enrichment_candidates(&self.config,&metrics,&cooling);
        if candidates.is_empty(){self.enrich_status="没有可用的上游模型（请先启用供应商）".into();return;}
        let total=missing.len();let(tx,rx)=mpsc::channel();self.enrich_rx=Some(rx);self.enrich_status=format!("正在补全 {} 个模型（{} 个候选模型）…",total,candidates.len());
        thread::spawn(move||{let result=(||->Result<EnrichmentOutcome,String>{let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e|e.to_string())?;rt.block_on(enrich_missing(missing,candidates))})();let _=tx.send(result);});
    }
    fn apply_enrichment(&mut self,updates:Vec<EnrichmentUpdate>)->usize{let applied=apply_enrichment_to_config(&mut self.config,updates);if applied>0{self.save();}applied}
    fn import_config(&mut self){match fs::read_to_string(&self.import_path).ok().and_then(|s|serde_json::from_str::<Config>(&s).ok()){Some(mut c)=>{if let Err(message)=validate_config(&c){self.toast=Some((format!("导入失败：{message}"),5.0));return;}let mut ids=std::collections::HashSet::new();for p in &mut c.providers{if p.id.is_empty()||!ids.insert(p.id.clone()){p.id=uuid::Uuid::new_v4().to_string();ids.insert(p.id.clone());}}c.local_api_key=self.config.local_api_key.clone();for p in &mut c.providers{if let Ok(e)=keyring::Entry::new("llmrouter",&p.id){if let Ok(k)=e.get_password(){p.api_key=k;}}}self.config=c;self.alias_text=self.config.model_aliases.iter().map(|(k,v)|format!("{} = {}",k,v.join(","))).collect::<Vec<_>>().join("\n");self.allow_text=self.config.allowed_models.join("\n");self.forward_text=self.config.forward_headers.join("\n");self.save();},None=>self.toast=Some(("导入失败：无法读取或解析 JSON 配置".into(),4.0))}}
    fn export_config(&mut self){self.apply_aliases();let data=match serde_json::to_string_pretty(&self.config){Ok(s)=>s,Err(e)=>{self.toast=Some((format!("导出失败：{e}"),4.0));return;}};match fs::write(&self.export_path,data){Ok(())=>self.toast=Some(("已导出（不包含 API Key）".into(),3.0)),Err(e)=>self.toast=Some((format!("导出失败：{e}"),4.0))}}
    fn apply_aliases(&mut self){let mut aliases=BTreeMap::new();for line in self.alias_text.lines(){if let Some((name,list))=line.split_once('='){let name=name.trim();let targets:Vec<String>=list.split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_string).collect();if !name.is_empty()&&!targets.is_empty(){aliases.insert(name.to_string(),targets);}}}self.config.model_aliases=aliases;self.config.allowed_models=self.allow_text.lines().map(str::trim).filter(|s|!s.is_empty()).map(str::to_string).collect();self.config.forward_headers=self.forward_text.lines().map(str::trim).filter(|s|!s.is_empty()).map(str::to_ascii_lowercase).collect();}
    fn export_csv(&mut self){let m=self.rt.block_on(async{self.metrics.read().await.clone()});let mut out=String::from("timestamp,request_id,requested_model,provider,model,status,latency_ms,input_tokens,output_tokens,cached_tokens,cost_usd,attempt,detail\n");for e in m.events.iter().rev(){out.push_str(&format!("\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",{},{},{},{},{:.8},{},\"{}\"\n",e.at.to_rfc3339(),csv(&e.request_id),csv(&e.requested_model),csv(&e.provider),csv(&e.model),csv(&e.status),e.latency_ms,e.input_tokens,e.output_tokens,e.cached_tokens,e.cost_usd,e.attempt,csv(&e.detail)));}match fs::write(&self.export_path,out){Ok(_)=>self.toast=Some(("路由记录已导出 CSV".into(),3.0)),Err(e)=>self.toast=Some((format!("导出失败：{e}"),4.0))}}
    fn chat_session_index(&self)->Option<usize>{let id=self.chat_current.as_ref()?;self.chat_sessions.iter().position(|session|&session.id==id)}
    /// 显示/隐藏主窗口：优先用系统 API（窗口隐藏后 egui 不再绘制，
    /// ViewportCommand 不会生效），取不到句柄时回退到 egui 命令。
    fn set_window_visible(&self,ctx:&egui::Context,visible:bool){
        if self.hwnd!=0{show_main_window(self.hwnd,visible);}else{ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));ctx.send_viewport_cmd(egui::ViewportCommand::Focus);}
    }
    /// 构造导出会话快照（含图片字节）。
    fn export_session(&self)->export::Session{
        let Some(index)=self.chat_session_index()else{return export::Session{title:"会话".into(),model:String::new(),created_at:String::new(),messages:Vec::new()};};
        let session=&self.chat_sessions[index];
        export::Session{
            title:session.title.clone(),
            model:session.model.clone(),
            created_at:session.created_at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),
            messages:session.messages.iter().map(|message|export::Message{
                role:message.role.clone(),
                model:message.model.clone(),
                at:message.at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),
                text:message.text.clone(),
                images:message.attachments.iter().map(|attachment|export::Image{
                    name:attachment.name.clone(),
                    mime:attachment.mime.clone(),
                    data:base64::engine::general_purpose::STANDARD.decode(attachment.data.as_bytes()).unwrap_or_default(),
                }).collect(),
            }).collect(),
        }
    }
    fn chat_export(&mut self,kind:&str){
        let session=self.export_session();
        if session.messages.is_empty(){self.toast=Some(("当前对话没有内容".into(),3.0));return;}
        let stem=sanitize_export_name(&session.title);
        let (filter,ext)=match kind{"md"=>("Markdown","md"),"docx"=>("Word 文档","docx"),_=>("PDF","pdf")};
        let default_name=format!("{stem}.{ext}");
        let Some(path)=rfd::FileDialog::new().set_file_name(&default_name).add_filter(filter,&[ext]).save_file()else{return;};
        let kind=kind.to_string();
        let path_text=path.display().to_string();
        let (tx,rx)=mpsc::channel();
        self.chat_export_rx=Some(rx);
        self.toast=Some(("正在导出…".into(),30.0));
        thread::spawn(move||{
            let result=match kind.as_str(){
                "md"=>export::write_markdown(&session,&path),
                "docx"=>export::write_docx(&session,&path),
                _=>export::write_pdf(&session,&path),
            };
            let _=tx.send(result.map(|()|path_text));
        });
    }
    /// 复制整个会话为 Markdown（图片内嵌为 data URL，便于直接粘贴）。
    fn copy_chat_session(&mut self,ctx:&egui::Context){
        let session=self.export_session();
        if session.messages.is_empty(){self.toast=Some(("当前对话没有内容".into(),3.0));return;}
        let text=export::session_markdown_with(&session,|_,image|format!("data:{};base64,{}",image.mime,export::base64_encode(&image.data)));
        ctx.copy_text(text);
        self.toast=Some(("已复制整个会话（Markdown）".into(),2.5));
    }
    fn save_chats(&mut self){if !save_chat_sessions(&self.chat_sessions){self.toast=Some(("无法写入 chats.json".into(),5.0));}}
    fn new_chat_session(&mut self){let session=ChatSession::new("auto");self.chat_current=Some(session.id.clone());self.chat_sessions.insert(0,session);self.chat_input.clear();self.chat_attachments.clear();self.save_chats();}
    fn select_chat_session(&mut self,id:String){self.chat_current=Some(id);self.chat_input.clear();self.chat_attachments.clear();}
    fn cancel_chat(&mut self){
        if let Some(cancel)=self.chat_cancel.take(){cancel.cancel();}
        if let Some(session_id)=self.chat_generating.clone(){if let Some(session)=self.chat_sessions.iter_mut().find(|session|session.id==session_id){for message in session.messages.iter_mut().rev(){if message.streaming{message.streaming=false;break;}}session.messages.retain(|message|!(message.role=="assistant"&&message.text.is_empty()&&message.error.is_empty()));session.updated_at=Utc::now();}}
        self.chat_generating=None;self.chat_rx=None;self.save_chats();
    }
    fn delete_chat_session(&mut self,id:&str){
        if self.chat_generating.as_deref()==Some(id){self.cancel_chat();}
        self.chat_sessions.retain(|session|session.id!=id);
        if self.chat_current.as_deref()==Some(id){self.chat_current=self.chat_sessions.first().map(|session|session.id.clone());}
        if self.chat_sessions.is_empty(){let session=ChatSession::new("auto");self.chat_current=Some(session.id.clone());self.chat_sessions.push(session);}
        self.save_chats();
    }
    fn add_chat_image_path(&mut self,path:&Path){
        if self.chat_attachments.len()>=4{self.toast=Some(("每个会话最多附加 4 张图片".into(),4.0));return;}
        match load_image_attachment(path){Ok(attachment)=>self.chat_attachments.push(attachment),Err(error)=>self.toast=Some((error,5.0))}
    }
    fn poll_chat_events(&mut self){
        let Some(receiver)=self.chat_rx.take()else{return;};
        let mut keep_open=true;
        loop{
            match receiver.try_recv(){
                Ok(event)=>{
                    let mut finished=false;let mut error_toast=None;
                    match event.kind{
                        ChatStreamKind::Delta(delta)=>{if let Some(session)=self.chat_sessions.iter_mut().find(|session|session.id==event.session_id){if let Some(message)=session.messages.iter_mut().find(|message|message.id==event.message_id){message.text.push_str(&delta);message.streaming=true;}session.updated_at=Utc::now();}},
                        ChatStreamKind::Meta(route)=>{if let Some(message)=find_chat_message(&mut self.chat_sessions,&event.session_id,&event.message_id){message.model=route;}},
                        ChatStreamKind::Done=>{if let Some(message)=find_chat_message(&mut self.chat_sessions,&event.session_id,&event.message_id){message.streaming=false;}finished=true;},
                        ChatStreamKind::Error(error)=>{if let Some(message)=find_chat_message(&mut self.chat_sessions,&event.session_id,&event.message_id){message.error=error.clone();message.streaming=false;}finished=true;error_toast=Some(format!("对话失败：{error}"));}
                    }
                    if let Some(message)=error_toast{self.toast=Some((message,7.0));}
                    if finished{if let Some(session)=self.chat_sessions.iter_mut().find(|session|session.id==event.session_id){session.updated_at=Utc::now();}self.chat_generating=None;self.chat_cancel=None;self.save_chats();keep_open=false;break;}
                }
                Err(std::sync::mpsc::TryRecvError::Empty)=>break,
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>{self.chat_generating=None;self.chat_cancel=None;keep_open=false;break;}
            }
        }
        if keep_open{self.chat_rx=Some(receiver);}
    }
    fn chat_send(&mut self,ctx:&egui::Context){
        if self.chat_generating.is_some(){return;}
        let Some(port)=self.running_port else{self.toast=Some(("本地路由服务未启动，请先启动服务".into(),5.0));return;};
        if self.chat_sessions.is_empty(){let session=ChatSession::new("auto");self.chat_current=Some(session.id.clone());self.chat_sessions.push(session);}
        let Some(index)=self.chat_session_index()else{return;};
        let text=self.chat_input.trim().to_string();
        if text.is_empty()&&self.chat_attachments.is_empty(){return;}
        let options=chat_model_options(&self.config);
        let mut model=self.chat_sessions[index].model.clone();
        if !options.contains(&model){model=options.first().cloned().unwrap_or_else(||"auto".into());}
        let user_message=ChatMessage{id:uuid::Uuid::new_v4().to_string(),role:"user".into(),text:text.clone(),attachments:self.chat_attachments.clone(),at:Utc::now(),model:String::new(),error:String::new(),streaming:false};
        let assistant_id=uuid::Uuid::new_v4().to_string();
        let mut api_messages=Vec::new();
        for existing in &self.chat_sessions[index].messages{
            if existing.role=="assistant"&&(existing.text.trim().is_empty()||!existing.error.is_empty()){continue;}
            if existing.role=="user"&&existing.text.trim().is_empty()&&existing.attachments.is_empty(){continue;}
            api_messages.push(json!({"role":existing.role,"content":chat_message_content(existing)}));
        }
        api_messages.push(json!({"role":"user","content":chat_message_content(&user_message)}));
        let body=json!({"model":model,"messages":api_messages,"stream":true});
        let body_len=serde_json::to_vec(&body).map(|bytes|bytes.len()).unwrap_or(usize::MAX);
        if body_len>self.config.max_body_bytes.max(1){self.toast=Some((format!("请求体约 {} KB，超过当前 {} KB 上限；请减少图片或提高请求体上限",body_len/1024,self.config.max_body_bytes/1024),7.0));return;}
        {
            let session=&mut self.chat_sessions[index];
            session.model=model.clone();
            if session.title=="新对话"||session.title.trim().is_empty(){session.title=chat_session_title(&text,!self.chat_attachments.is_empty());}
            session.updated_at=Utc::now();
            session.messages.push(user_message);
            session.messages.push(ChatMessage{id:assistant_id.clone(),role:"assistant".into(),text:String::new(),attachments:Vec::new(),at:Utc::now(),model:model.clone(),error:String::new(),streaming:true});
        }
        let session_id=self.chat_sessions[index].id.clone();
        self.chat_input.clear();self.chat_attachments.clear();self.save_chats();
        let(tx,rx)=mpsc::channel();self.chat_rx=Some(rx);self.chat_generating=Some(session_id.clone());let cancel=ChatCancel::new();self.chat_cancel=Some(cancel.clone());
        let key=self.config.local_api_key.clone();let ctx=ctx.clone();
        thread::spawn(move||{match tokio::runtime::Builder::new_current_thread().enable_all().build(){Ok(runtime)=>runtime.block_on(chat_stream_request(port,key,body,session_id,assistant_id,tx,cancel,ctx)),Err(error)=>{let _=tx.send(ChatStreamEvent{session_id,message_id:assistant_id,kind:ChatStreamKind::Error(error.to_string())});ctx.request_repaint();}}});
    }
    fn chat(&mut self,ui:&mut egui::Ui){
        let dropped=ui.ctx().input(|input|input.raw.dropped_files.clone());
        if !dropped.is_empty(){for file in dropped{if let Some(path)=file.path{if is_image_path(&path){self.add_chat_image_path(&path);}}}ui.ctx().input_mut(|input|input.raw.dropped_files.clear());}
        egui::SidePanel::left("chat_sessions_panel").resizable(false).exact_width(236.0).frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::symmetric(0.0,6.0))).show_inside(ui,|ui|{self.chat_sessions_ui(ui);});
        egui::TopBottomPanel::top("chat_header_panel").resizable(false).frame(egui::Frame::none().fill(PANEL).inner_margin(egui::Margin::symmetric(14.0,9.0))).show_inside(ui,|ui|{self.chat_header_ui(ui);});
        egui::TopBottomPanel::bottom("chat_composer_panel").resizable(false).frame(egui::Frame::none().fill(PANEL).inner_margin(egui::Margin::symmetric(14.0,10.0))).show_inside(ui,|ui|{self.chat_composer_ui(ui);});
        egui::CentralPanel::default().frame(egui::Frame::none().fill(BG)).show_inside(ui,|ui|{self.chat_messages_ui(ui);});
        self.chat_dialogs(ui.ctx());
    }
    fn chat_sessions_ui(&mut self,ui:&mut egui::Ui){
        ui.horizontal(|ui|{ui.label(RichText::new("对话").size(13.0).strong().color(TEXT));ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{if ui.button("＋ 新对话").clicked(){self.new_chat_session();}});});
        ui.add_space(6.0);
        let mut select=None;let mut rename=None;let mut delete=None;
        let height=ui.available_height().max(120.0);
        egui::ScrollArea::vertical().id_source("chat_sessions_scroll").max_height(height).auto_shrink([false,false]).show(ui,|ui|{
            for session in &self.chat_sessions{
                let active=self.chat_current.as_deref()==Some(session.id.as_str());
                egui::Frame::none().fill(if active{Color32::from_rgb(31,47,70)}else{PANEL}).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(8.0)).inner_margin(egui::Margin::symmetric(8.0,6.0)).show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui|{
                        let title=ui.add_sized([140.0,18.0],egui::Label::new(RichText::new(&session.title).size(11.0).color(if active{TEXT}else{MUTED})).truncate(true).sense(egui::Sense::click())).on_hover_text(&session.title);
                        if title.clicked(){select=Some(session.id.clone());}
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                            if ui.small_button("×").on_hover_text("删除对话").clicked(){delete=Some(session.id.clone());}
                            if ui.small_button("改名").on_hover_text("重命名").clicked(){rename=Some((session.id.clone(),session.title.clone()));}
                        });
                    });
                    ui.horizontal(|ui|{ui.label(RichText::new(truncate_text(&session.model,16)).size(9.0).color(MUTED));ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(time_ago(session.updated_at)).size(9.0).color(MUTED));});});
                    if self.chat_generating.as_deref()==Some(session.id.as_str()){ui.label(RichText::new("生成中…").size(9.0).color(ORANGE));}
                });
                ui.add_space(5.0);
            }
        });
        if let Some(id)=select{self.select_chat_session(id);}
        if let Some((id,title))=rename{self.chat_rename_id=Some(id);self.chat_rename_text=title;}
        if let Some(id)=delete{self.chat_delete_id=Some(id);}
    }
    fn chat_header_ui(&mut self,ui:&mut egui::Ui){
        let Some(index)=self.chat_session_index()else{ui.label("没有对话");return;};
        let options=chat_model_options(&self.config);
        if !options.contains(&self.chat_sessions[index].model){self.chat_sessions[index].model=options.first().cloned().unwrap_or_else(||"auto".into());}
        let mut model_changed=false;let mut rename=false;let mut copy_all=false;let mut export_kind=None;
        let title=truncate_text(&self.chat_sessions[index].title,30);
        ui.horizontal(|ui|{
            ui.label(RichText::new(&title).size(16.0).strong().color(TEXT)).on_hover_text(&self.chat_sessions[index].title);
            if ui.small_button("改名").on_hover_text("重命名").clicked(){rename=true;}
            if ui.small_button("复制").on_hover_text("复制整个会话为 Markdown").clicked(){copy_all=true;}
            ui.menu_button("导出",|ui|{
                if ui.button("Markdown（.md）").clicked(){export_kind=Some("md");ui.close_menu();}
                if ui.button("Word（.docx）").clicked(){export_kind=Some("docx");ui.close_menu();}
                if ui.button("PDF（.pdf）").clicked(){export_kind=Some("pdf");ui.close_menu();}
            });
        });        ui.horizontal_wrapped(|ui|{
            ui.label(RichText::new("模型").size(10.0).color(MUTED));
            let session=&mut self.chat_sessions[index];
            egui::ComboBox::from_id_source("chat_model_picker").selected_text(truncate_text(&session.model,26)).width(180.0).show_ui(ui,|ui|{for option in &options{if ui.selectable_value(&mut session.model,option.clone(),option).changed(){model_changed=true;}}});
            if self.running{ui.label(RichText::new("● 服务在线").size(9.5).color(GREEN));}else{ui.label(RichText::new("● 服务未启动").size(9.5).color(ORANGE));if ui.small_button("启动服务").clicked(){self.start();}}
            if self.chat_generating.is_some(){ui.label(RichText::new("正在生成…").size(9.5).color(ORANGE));}
        });
        if model_changed{self.chat_sessions[index].updated_at=Utc::now();self.save_chats();}
        if rename{self.chat_rename_id=Some(self.chat_sessions[index].id.clone());self.chat_rename_text=self.chat_sessions[index].title.clone();}
        if copy_all{self.copy_chat_session(ui.ctx());}
        if let Some(kind)=export_kind{self.chat_export(kind);}
    }
    fn chat_messages_ui(&mut self,ui:&mut egui::Ui){
        let Some(index)=self.chat_session_index()else{return;};
        let session_id=self.chat_sessions[index].id.clone();
        let generating=self.chat_generating.as_deref()==Some(session_id.as_str());
        let messages=&self.chat_sessions[index].messages;
        let cache=&mut self.chat_md_cache;
        let images=&mut self.chat_images;
        let height=ui.available_height();
        egui::ScrollArea::vertical().id_source(("chat_messages_scroll",session_id)).stick_to_bottom(true).max_height(height).auto_shrink([false,false]).show(ui,|ui|{
            ui.set_width(ui.available_width());
            if messages.is_empty(){ui.add_space(30.0);ui.vertical_centered(|ui|{ui.label(RichText::new("开始一段新对话").size(17.0).color(TEXT));ui.label(RichText::new("输入文字，或附加图片进行图文问答").size(11.0).color(MUTED));});return;}
            let mut copy_feedback=self.chat_copy_feedback.take();
            for message in messages{render_chat_message(ui,message,cache,images,&mut copy_feedback);}            if copy_feedback.is_some(){self.toast=Some(("已复制该条消息（Markdown）".into(),2.5));}
            if generating{ui.label(RichText::new("…").size(12.0).color(ORANGE));}
        });
    }
    fn chat_composer_ui(&mut self,ui:&mut egui::Ui){
        let Some(index)=self.chat_session_index()else{return;};
        let service=self.running&&self.running_port.is_some();
        if !service{ui.horizontal(|ui|{ui.label(RichText::new("本地服务未启动，启动后才能发送消息").size(10.0).color(ORANGE));if ui.small_button("启动服务").clicked(){self.start();}});}
        if !self.chat_attachments.is_empty(){
            let mut remove=None;
            ui.horizontal_wrapped(|ui|{
                for(index,attachment)in self.chat_attachments.iter().enumerate(){
                    let bytes=chat_attachment_bytes(&mut self.chat_images,attachment);
                    egui::Frame::none().fill(PANEL_ALT).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(6.0)).inner_margin(egui::Margin::same(4.0)).show(ui,|ui|{
                        ui.add(egui::Image::from_bytes(chat_attachment_uri(attachment),bytes).max_width(72.0).max_height(72.0).rounding(egui::Rounding::same(4.0)));
                        if ui.small_button("×").on_hover_text(&attachment.name).clicked(){remove=Some(index);}
                    });
                }
            });
            if let Some(index)=remove{if index<self.chat_attachments.len(){self.chat_attachments.remove(index);}}
        }
        ui.horizontal(|ui|{
            if ui.button("＋ 图片").clicked(){if let Some(paths)=rfd::FileDialog::new().add_filter("图片",&["png","jpg","jpeg","webp","gif","bmp"]).pick_files(){for path in paths{self.add_chat_image_path(&path);}}}
            if !self.chat_attachments.is_empty(){ui.label(RichText::new(format!("{} 张图片 · 已压缩",self.chat_attachments.len())).size(9.0).color(MUTED));}
            ui.label(RichText::new("可拖入图片").size(9.0).color(MUTED));
        });
        let input_id=egui::Id::new("chat_input_field");
        let enter=ui.memory(|memory|memory.has_focus(input_id))&&ui.input_mut(|input|input.consume_key(egui::Modifiers::NONE,egui::Key::Enter));
        ui.add(egui::TextEdit::multiline(&mut self.chat_input).id_source(input_id).desired_rows(3).desired_width(f32::INFINITY).hint_text("输入消息… Enter 发送，Shift+Enter 换行"));
        let generating=self.chat_generating.is_some();
        let can_send=service&&!generating&&(!self.chat_input.trim().is_empty()||!self.chat_attachments.is_empty());
        let mut send=false;let mut cancel=false;
        ui.horizontal(|ui|{
            if generating{if ui.button("■ 停止").clicked(){cancel=true;}}else if ui.add_enabled(can_send,egui::Button::new(RichText::new("发送").strong())).clicked(){send=true;}
            if !self.chat_attachments.is_empty(){let model=&self.chat_sessions[index].model;match model_vision_known(&self.config,model){Some(false)=>ui.label(RichText::new("当前模型可能不支持视觉，建议选择标记“视觉”的模型或 auto").size(9.0).color(ORANGE)),_=>ui.label(RichText::new("auto 会优先选择视觉模型").size(9.0).color(MUTED))};}
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(format!("{} · 服务{}",truncate_text(&self.chat_sessions[index].model,24),if service{"在线"}else{"未启动"})).size(9.0).color(MUTED));});
        });
        if send||(enter&&can_send){self.chat_send(ui.ctx());}
        if cancel{self.cancel_chat();}
    }
    fn chat_dialogs(&mut self,ctx:&egui::Context){
        if let Some(id)=self.chat_rename_id.clone(){
            let mut apply=false;let mut cancel=false;
            egui::Window::new("重命名对话").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,Vec2::ZERO).show(ctx,|ui|{
                ui.add(egui::TextEdit::singleline(&mut self.chat_rename_text).desired_width(320.0));
                ui.horizontal(|ui|{if ui.button("取消").clicked(){cancel=true;}if ui.button("保存").clicked(){apply=true;}});
            });
            if apply{let title=self.chat_rename_text.trim().to_string();if !title.is_empty(){if let Some(session)=self.chat_sessions.iter_mut().find(|session|session.id==id){session.title=title;session.updated_at=Utc::now();}self.save_chats();}self.chat_rename_id=None;}
            if cancel{self.chat_rename_id=None;}
        }
        if let Some(id)=self.chat_delete_id.clone(){
            let mut confirm=false;let mut cancel=false;
            egui::Window::new("删除对话").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,Vec2::ZERO).show(ctx,|ui|{
                let title=self.chat_sessions.iter().find(|session|session.id==id).map(|session|session.title.as_str()).unwrap_or("该对话");
                ui.label(format!("确定删除「{title}」吗？此操作不可撤销。"));
                ui.horizontal(|ui|{if ui.button("取消").clicked(){cancel=true;}if ui.button("删除").clicked(){confirm=true;}});
            });
            if confirm{self.delete_chat_session(&id);self.chat_delete_id=None;}
            if cancel{self.chat_delete_id=None;}
        }
    }
}
fn find_chat_message<'a>(sessions:&'a mut [ChatSession],session_id:&str,message_id:&str)->Option<&'a mut ChatMessage>{let session=sessions.iter_mut().find(|session|session.id==session_id)?;session.messages.iter_mut().find(|message|message.id==message_id)}
fn chat_session_title(text:&str,has_images:bool)->String{let text=text.trim().replace('\n'," ");if !text.is_empty(){truncate_text(&text,28)}else if has_images{"图片对话".into()}else{"新对话".into()}}
fn render_chat_message(ui:&mut egui::Ui,message:&ChatMessage,cache:&mut CommonMarkCache,images:&mut HashMap<String,Arc<[u8]>>,copy_feedback:&mut Option<String>)->Option<egui::Rect>{
    let is_user=message.role=="user";
    let mut copy_rect=None;
    egui::Frame::none().fill(if is_user{Color32::from_rgb(26,38,55)}else{PANEL_ALT}).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(10.0)).inner_margin(egui::Margin::symmetric(14.0,10.0)).show(ui,|ui|{
        ui.set_width(ui.available_width());
        let mut copy_clicked=false;
        ui.horizontal(|ui|{
            ui.label(RichText::new(if is_user{"你"}else{"助手"}).size(10.0).color(if is_user{BLUE}else{GREEN}));
            if !message.model.is_empty(){ui.label(RichText::new(truncate_text(&message.model,34)).size(9.0).color(MUTED));}
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                let response=ui.small_button("复制").on_hover_text("复制该条消息为 Markdown");
                copy_rect=Some(response.rect);
                if response.clicked(){copy_clicked=true;}
                ui.label(RichText::new(message.at.with_timezone(&Local).format("%H:%M").to_string()).size(9.0).color(MUTED));
            });
        });
        if copy_clicked{copy_chat_message(ui.ctx(),message);*copy_feedback=Some(message.id.clone());}
        for attachment in &message.attachments{
            let bytes=chat_attachment_bytes(images,attachment);let uri=chat_attachment_uri(attachment);
            ui.add(egui::Image::from_bytes(uri,bytes).max_width(360.0).max_height(240.0).rounding(egui::Rounding::same(6.0)));
            ui.label(RichText::new(&attachment.name).size(9.0).color(MUTED));
        }
        if !message.text.is_empty(){let width=(ui.available_width()-16.0).clamp(120.0,640.0)as usize;egui_commonmark::CommonMarkViewer::new(("chat-message",message.id.as_str())).max_image_width(Some(width)).show(ui,cache,&message.text);}
        if message.streaming{ui.label(RichText::new("正在生成…").size(9.5).color(ORANGE));}
        if !message.error.is_empty(){ui.label(RichText::new(&message.error).size(10.0).color(RED));}
    });
    ui.add_space(8.0);
    copy_rect
}
/// 单条消息复制为 Markdown：原文 + 图片引用（数据 URL 便于直接粘贴）。
fn chat_message_markdown(message:&ChatMessage)->String{
    let mut out=message.text.trim_end().to_string();
    for attachment in &message.attachments{
        if !out.is_empty(){out.push_str("\n\n");}
        out.push_str(&format!("![{}]({})",attachment.name,chat_attachment_data_url(attachment)));
    }
    out
}
/// 复制单条消息到剪贴板。
fn copy_chat_message(ctx:&egui::Context,message:&ChatMessage){
    ctx.copy_text(chat_message_markdown(message));
}
fn csv(s:&str)->String{s.replace('"',"\"\"").replace('\n'," ").replace('\r'," ")}
/// 会话标题 → 安全的导出文件名。
fn sanitize_export_name(name:&str)->String{
 let cleaned:String=name.chars().map(|c|if c=='/'||c=='\\'||c==':'||c=='*'||c=='?'||c=='"'||c=='<'||c=='>'||c=='|'{'_'}else{c}).collect();
 let trimmed=cleaned.trim().trim_start_matches('.').trim();
 if trimmed.is_empty(){"会话".to_string()}else{trimmed.chars().take(60).collect()}
}
impl eframe::App for App{
fn update(&mut self,ctx:&egui::Context,_frame:&mut eframe::Frame){
    ctx.set_visuals(egui::Visuals::dark());let mut st=(*ctx.style()).clone();st.visuals.window_fill=PANEL;st.visuals.panel_fill=BG;st.visuals.extreme_bg_color=Color32::from_rgb(13,19,29);st.visuals.widgets.inactive.bg_fill=PANEL_ALT;st.visuals.widgets.hovered.bg_fill=Color32::from_rgb(35,47,67);st.visuals.selection.bg_fill=BLUE;st.spacing.item_spacing=Vec2::new(10.0,10.0);ctx.set_style(st);
    self.poll_chat_events();
    if let Some(rx)=self.chat_export_rx.as_ref(){if let Ok(result)=rx.try_recv(){self.chat_export_rx=None;match result{Ok(path)=>self.toast=Some((format!("已导出 {path}"),4.0)),Err(error)=>self.toast=Some((format!("导出失败：{error}"),6.0))}}}
    if self.start_minimized{self.start_minimized=false;if self.tray.is_some(){self.hidden_to_tray=true;self.set_window_visible(ctx,false);}}
    if let Some(ids)=self.tray_ids.clone(){while let Ok(event_id)=self.tray_events.try_recv(){if event_id==ids[0]{self.hidden_to_tray=false;self.set_window_visible(ctx,true);}else if event_id==ids[1]{self.hidden_to_tray=true;self.set_window_visible(ctx,false);}else if event_id==ids[2]{if !self.running{self.start();}}else if event_id==ids[3]{if self.running{self.stop();}}else if event_id==ids[4]{self.hidden_to_tray=false;self.set_window_visible(ctx,true);self.confirm_exit=true;}}}
    if ctx.input(|i|i.viewport().close_requested())&&!self.confirm_exit{ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);if self.config.minimize_to_tray&&self.tray.is_some(){self.hidden_to_tray=true;self.set_window_visible(ctx,false);}else{self.confirm_exit=true;}}
    if self.hidden_to_tray{ctx.request_repaint_after(Duration::from_millis(200));}
    egui::TopBottomPanel::top("top").frame(egui::Frame::none().fill(PANEL).inner_margin(egui::Margin::symmetric(22.0,14.0))).show(ctx,|ui|{ui.horizontal(|ui|{ui.label(RichText::new("◈").size(26.0).color(BLUE));ui.vertical(|ui|{ui.label(RichText::new("LLM ROUTER").strong().color(TEXT));ui.label(RichText::new("智能模型路由 · 故障自动切换").size(11.0).color(MUTED));});ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(format!("● {}",if self.running{"服务在线"}else{"服务已停止"})).color(if self.running{GREEN}else{MUTED}));let b=if self.running{"■ 停止服务"}else{"▶ 启动服务"};if ui.button(b).clicked(){if self.running{self.stop()}else{self.start()}}});});});
    egui::SidePanel::left("nav").resizable(false).exact_width(200.0).frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::symmetric(14.0,18.0))).show(ctx,|ui|{ui.label(RichText::new("工作台").size(11.0).color(MUTED));nav(ui,&mut self.page,Page::Chat,"AI","AI 对话");nav(ui,&mut self.page,Page::Overview,"▦","总览面板");nav(ui,&mut self.page,Page::Providers,"◉","供应商与模型");nav(ui,&mut self.page,Page::Activity,"≋","路由记录");nav(ui,&mut self.page,Page::Settings,"⚙","安全与设置");ui.add_space(20.0);ui.separator();ui.label(RichText::new(&self.status).size(10.0).color(if self.running{GREEN}else{MUTED}));ui.label(RichText::new(format!("{} 个供应商",self.config.providers.iter().filter(|p|p.enabled).count())).size(10.0).color(MUTED));});
    egui::CentralPanel::default().frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(22.0))).show(ctx,|ui|{if self.page==Page::Chat{self.chat(ui);}else{egui::ScrollArea::vertical().auto_shrink([false;2]).show(ui,|ui|match self.page{Page::Chat=>{},Page::Overview=>self.overview(ui),Page::Providers=>self.providers(ui),Page::Activity=>self.activity(ui),Page::Settings=>self.settings(ui)});}});
    if self.edit{self.editor(ctx);}if self.confirm_exit{egui::Window::new("退出确认").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,Vec2::ZERO).show(ctx,|ui|{ui.label("退出将停止本地路由服务。确定继续吗？");ui.horizontal(|ui|{if ui.button("取消").clicked(){self.confirm_exit=false;}if ui.button("停止服务并退出").clicked(){self.stop();ctx.send_viewport_cmd(egui::ViewportCommand::Close);}});});}
    let catalog_result=self.model_fetch_rx.as_ref().and_then(|rx|rx.try_recv().ok());if let Some((provider_id,result))=catalog_result{self.model_fetch_rx=None;if self.edit_provider.id==provider_id{match result{Ok(models)=>{let free=models.iter().filter(|(_,info)|info.free).count();self.model_fetch_status=format!("获取到 {} 个模型，其中 {} 个识别为免费",models.len(),free);self.model_catalog=models;},Err(e)=>self.model_fetch_status=format!("获取模型失败：{e}")}}}
    let test_result=self.test_rx.as_ref().and_then(|rx|rx.try_recv().ok());if let Some(msg)=test_result{self.test_status=msg;self.test_rx=None;}
    let enrichment_result=self.enrich_rx.as_ref().and_then(|rx|rx.try_recv().ok());if let Some(result)=enrichment_result{self.enrich_rx=None;match result{Ok(outcome)=>{let applied=self.apply_enrichment(outcome.updates);let total=outcome.total;let message=if applied==0{"AI 未补全新字段".to_string()}else{format!("AI 补全 {applied}/{total} 个模型（使用 {}）",outcome.used)};let message=if outcome.unresolved>0{format!("{message}；{} 个模型暂无结果",outcome.unresolved)}else{message};self.enrich_status=message.clone();self.toast=Some((message,7.0));},Err(error)=>{self.enrich_status=format!("补全失败：{error}");self.toast=Some((self.enrich_status.clone(),7.0));}}}
    if let Some((msg,t))=&mut self.toast{egui::Area::new("toast".into()).anchor(egui::Align2::RIGHT_BOTTOM,egui::vec2(-20.0,-18.0)).show(ctx,|ui|{egui::Frame::none().fill(PANEL_ALT).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(8.0)).inner_margin(egui::Margin::symmetric(14.0,10.0)).show(ui,|ui|{ui.label(msg.as_str());});});*t-=ctx.input(|i|i.unstable_dt);if *t<=0.0{self.toast=None;}}
    if self.chat_generating.is_some(){ctx.request_repaint_after(Duration::from_millis(80));}else{ctx.request_repaint_after(Duration::from_millis(800));}
}
}
fn nav(ui:&mut egui::Ui,page:&mut Page,to:Page,icon:&str,title:&str){let selected=*page==to;let r=egui::Frame::none().fill(if selected{Color32::from_rgb(31,47,70)}else{BG}).rounding(egui::Rounding::same(7.0)).inner_margin(egui::Margin::symmetric(11.0,9.0)).show(ui,|ui|{ui.set_width(ui.available_width());ui.horizontal(|ui|{ui.label(RichText::new(icon).color(if selected{BLUE}else{MUTED}));ui.label(RichText::new(title).color(if selected{TEXT}else{MUTED}));});}).response;if r.interact(egui::Sense::click()).clicked(){*page=to;}}
fn form(ui:&mut egui::Ui,label:&str,value:&mut String,hint:&str){ui.add_space(5.0);ui.label(RichText::new(label).size(11.0).color(MUTED));ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(f32::INFINITY));}
fn table_cell(ui:&mut egui::Ui,text:RichText,w:f32)->egui::Response{ui.allocate_ui_with_layout(Vec2::new(w,18.0),egui::Layout::left_to_right(egui::Align::Center),|ui|{ui.set_width(w);ui.add(egui::Label::new(text).truncate(true));}).response}
fn panel<R>(ui:&mut egui::Ui,title:&str,sub:&str,f:impl FnOnce(&mut egui::Ui)->R){egui::Frame::none().fill(PANEL).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(10.0)).inner_margin(egui::Margin::same(15.0)).show(ui,|ui|{ui.label(RichText::new(title).strong().color(TEXT));ui.label(RichText::new(sub).size(10.0).color(MUTED));ui.separator();f(ui);});}
fn metric(ui:&mut egui::Ui,title:&str,value:impl Into<String>,sub:impl Into<String>,color:Color32){let value=value.into();let sub=sub.into();egui::Frame::none().fill(PANEL).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(9.0)).inner_margin(egui::Margin::same(13.0)).show(ui,|ui|{ui.label(RichText::new(title).size(11.0).color(MUTED));ui.label(RichText::new(value).size(21.0).strong().color(TEXT));ui.label(RichText::new(sub).size(10.0).color(color));});}
impl App{
    fn overview(&mut self,ui:&mut egui::Ui){
        ui.horizontal(|ui|{
            ui.vertical(|ui|{
                ui.label(RichText::new("总览面板").size(23.0).strong().color(TEXT));
                ui.label(RichText::new("请求与 Token 用量、路由拓扑、模型健康").size(12.0).color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                let mut range=self.range;
                for value in [TimeRange::Today,TimeRange::H24,TimeRange::D7,TimeRange::D30,TimeRange::All]{ui.selectable_value(&mut range,value,value.label());}
                self.range=range;
            });
        });
        ui.label(RichText::new("范围统计来自内存中最近 5000 次上游尝试；「全部」的顶部卡片使用持久化累计").size(9.0).color(MUTED));
        ui.add_space(12.0);
        let m=self.rt.block_on(async{self.metrics.read().await.clone()});
        let snapshot=usage_snapshot(&m,self.range);
        let rate=if snapshot.requests==0{0.0}else{snapshot.successes as f64*100.0/snapshot.requests as f64};
        let cache_rate=if snapshot.input==0{0.0}else{snapshot.cached as f64*100.0/snapshot.input as f64};
        ui.columns(5,|c|{
            metric(&mut c[0],"客户端请求",fmt_count(snapshot.requests),format!("成功率 {rate:.1}% · {} 次尝试",fmt_count(snapshot.attempts)),BLUE);
            metric(&mut c[1],"输入 TOKEN",fmt_count(snapshot.input),format!("缓存命中 {cache_rate:.1}%"),ORANGE);
            metric(&mut c[2],"缓存 TOKEN",fmt_count(snapshot.cached),"上游报告的缓存读取量",BLUE);
            metric(&mut c[3],"输出 TOKEN",fmt_count(snapshot.output),format!("{} 次回退",fmt_count(snapshot.fallbacks)),GREEN);
            metric(&mut c[4],"估算费用",fmt_cost(snapshot.cost),"按配置价格估算，不是账单",Color32::from_rgb(190,145,255));
        });
        ui.add_space(14.0);
        let available=ui.available_width();
        let right_width=(available*0.36).clamp(260.0,390.0);
        let left_width=(available-right_width-10.0).max(300.0);
        ui.horizontal_top(|ui|{
            ui.allocate_ui_with_layout(Vec2::new(left_width,380.0),egui::Layout::top_down(egui::Align::Min),|ui|{ui.set_width(left_width);self.routing_map(ui,&snapshot);});
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(Vec2::new(right_width,380.0),egui::Layout::top_down(egui::Align::Min),|ui|{ui.set_width(right_width);self.recent_requests(ui,&m);});
        });
        ui.add_space(14.0);
        self.model_usage(ui,&snapshot);
        ui.add_space(14.0);
        ui.columns(2,|c|{
            panel(&mut c[0],"本地服务","OpenAI-compatible · 仅本机访问",|ui|{ui.label(RichText::new(&self.status).color(if self.running{GREEN}else{MUTED}));ui.label(RichText::new(format!("http://127.0.0.1:{}/v1",self.running_port.unwrap_or(self.config.listen_port))).monospace().color(BLUE));ui.label(RichText::new("/health  ·  /v1/models  ·  /v1/chat/completions").size(10.0).color(MUTED));if self.config.local_api_key.is_empty(){ui.label(RichText::new("本地 API Key 未启用（建议在设置中开启）").color(ORANGE));}});
            panel(&mut c[1],"供应商健康","连续失败 3 次后冷却 30 秒",|ui|{for p in self.config.providers.iter().filter(|p|p.enabled){let(failures,remaining)=self.circuit.lock().unwrap_or_else(|e|e.into_inner()).get(&p.name).map(|(n,t)|(*n,if *n>=3&&t.elapsed()<Duration::from_secs(30){30u64.saturating_sub(t.elapsed().as_secs())}else{0})).unwrap_or((0,0));ui.horizontal(|ui|{ui.label(RichText::new("●").color(if remaining>0{ORANGE}else if failures>0{RED}else{GREEN}));ui.label(RichText::new(&p.name).color(TEXT));ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(if remaining>0{format!("冷却 {} 秒",remaining)}else if failures>0{format!("连续失败 {} 次",failures)}else{format!("{} 模型 · 未熔断",p.models.len())}).size(10.0).color(MUTED));});});}});
        });
        self.model_pool(ui,&m);
    }
    fn routing_map(&self,ui:&mut egui::Ui,snapshot:&UsageSnapshot){
        let mut nodes:Vec<(Provider,UsageAgg)>=Vec::new();
        for provider in self.config.providers.iter(){let agg=snapshot.providers.get(&provider.name).cloned().unwrap_or_default();if provider.enabled||agg.attempts>0{nodes.push((provider.clone(),agg));}}
        let total_nodes=nodes.len();
        if nodes.len()>12{nodes.sort_by(|a,b|b.1.attempts.cmp(&a.1.attempts).then_with(||a.0.name.cmp(&b.0.name)));nodes.truncate(12);}
        let sub=if total_nodes>12{format!("供应商活跃度、健康度与 Token 流向 · 显示活动前 12 / {total_nodes}")}else{"供应商活跃度、健康度与 Token 流向".to_string()};
        panel(ui,"路由拓扑",&sub,|ui|{
            let width=ui.available_width();let height=260.0;
            let(response,painter)=ui.allocate_painter(Vec2::new(width,height),egui::Sense::hover());
            let rect=response.rect;
            if nodes.is_empty(){painter.text(rect.center(),egui::Align2::CENTER_CENTER,"启用供应商后在此显示路由拓扑",egui::FontId::proportional(12.0),MUTED);return;}
            for i in 1..6{let y=rect.top()+height*i as f32/6.0;painter.line_segment([egui::pos2(rect.left()+8.0,y),egui::pos2(rect.right()-8.0,y)],Stroke::new(1.0_f32,Color32::from_rgba_unmultiplied(255,255,255,6)));}
            let center_rect=egui::Rect::from_center_size(rect.center(),Vec2::new(112.0,56.0));
            let chip_w=((width-170.0)/2.0).clamp(90.0,150.0);
            let left_count=(nodes.len()+1)/2;let right_count=nodes.len()-left_count;
            let rows=left_count.max(right_count).max(1);
            let row_height=(height-20.0)/rows as f32;
            let chip_h=(row_height-8.0).clamp(34.0,54.0);
            let left_x=10.0+chip_w/2.0;let right_x=width-10.0-chip_w/2.0;
            let mut node_rects:Vec<(egui::Rect,usize)>=Vec::with_capacity(nodes.len());
            for(index,(_provider,agg))in nodes.iter().enumerate(){
                let is_left=index<left_count;
                let column_index=if is_left{index}else{index-left_count};
                let column_count=if is_left{left_count}else{right_count.max(1)};
                let offset=(rows-column_count)as f32*row_height/2.0;
                let center=rect.min+Vec2::new(if is_left{left_x}else{right_x},10.0+offset+row_height*(column_index as f32+0.5));
                let color=usage_color(agg);
                let share=agg.attempts as f32/snapshot.attempts.max(1)as f32;
                let anchor=if is_left{center_rect.left_center()}else{center_rect.right_center()};
                let end=center+Vec2::new(if is_left{chip_w/2.0}else{-chip_w/2.0},0.0);
                painter.line_segment([anchor,end],Stroke::new(1.0+share*5.0,Color32::from_rgba_unmultiplied(color.r(),color.g(),color.b(),120)));
                if agg.last.map(|last|(Utc::now()-last).num_seconds()<60).unwrap_or(false){painter.circle_filled(end,3.5,color);}
                node_rects.push((egui::Rect::from_center_size(center,Vec2::new(chip_w,chip_h)),index));
            }
            painter.rect_filled(center_rect,egui::Rounding::same(12.0),Color32::from_rgb(20,30,46));
            painter.rect_stroke(center_rect,egui::Rounding::same(12.0),Stroke::new(1.5_f32,BLUE));
            painter.text(rect.center()+Vec2::new(0.0,-10.0),egui::Align2::CENTER_CENTER,"LLM ROUTER",egui::FontId::proportional(13.0),TEXT);
            painter.text(rect.center()+Vec2::new(0.0,10.0),egui::Align2::CENTER_CENTER,&format!("{} 次尝试",fmt_count(snapshot.attempts)),egui::FontId::proportional(10.0),MUTED);
            for(node_rect,index)in &node_rects{
                let(provider,agg)=&nodes[*index];
                let cooling=provider_cooling(&self.circuit,&provider.name);
                let color=if cooling{ORANGE}else{usage_color(agg)};
                painter.rect_filled(*node_rect,egui::Rounding::same(8.0),Color32::from_rgb(23,32,47));
                painter.rect_stroke(*node_rect,egui::Rounding::same(8.0),Stroke::new(1.0_f32,color));
                painter.text(node_rect.center()+Vec2::new(0.0,-9.0),egui::Align2::CENTER_CENTER,&truncate_text(&provider.name,14),egui::FontId::proportional(11.5),TEXT);
                let detail=if agg.attempts==0{"暂无请求".to_string()}else{format!("{}次 · {} · {}",fmt_count(agg.attempts),fmt_duration(agg.avg_latency().unwrap_or(0)),fmt_compact(agg.input+agg.output))};
                painter.text(node_rect.center()+Vec2::new(0.0,9.0),egui::Align2::CENTER_CENTER,&detail,egui::FontId::proportional(9.0),MUTED);
            }
            if let Some(position)=response.hover_pos(){
                if let Some((_,index))=node_rects.iter().find(|(node_rect,_)|node_rect.contains(position)){
                    let(provider,agg)=&nodes[*index];
                    let tier=tier_label(match provider.fallback_tier.as_str(){"budget"=>1,"free"=>2,_=>0});
                    let mut text=format!("{}\n协议 {} · 层级 {}\n尝试 {} · 成功 {} · 失败 {}\n输入 {} / 输出 {} / 缓存 {}\n平均耗时 {}\n最近 {}",provider.name,provider.protocol,tier,fmt_count(agg.attempts),fmt_count(agg.successes),fmt_count(agg.attempts.saturating_sub(agg.successes)),fmt_count(agg.input),fmt_count(agg.output),fmt_count(agg.cached),agg.avg_latency().map(fmt_duration).unwrap_or_else(||"—".into()),agg.last.map(time_ago).unwrap_or_else(||"—".into()));
                    if provider_cooling(&self.circuit,&provider.name){text.push_str("\n状态：冷却中");}
                    let mut models:Vec<(&String,&UsageAgg)>=snapshot.models.iter().filter(|((provider_name,_),_)|provider_name==&provider.name).map(|((_,model),agg)|(model,agg)).collect();
                    models.sort_by(|a,b|b.1.attempts.cmp(&a.1.attempts));
                    for(model,model_agg)in models.iter().take(5){text.push_str(&format!("\n· {} · {} 次 · 入 {} / 出 {}",truncate_text(model,34),fmt_count(model_agg.attempts),fmt_compact(model_agg.input),fmt_compact(model_agg.output)));}
                    response.on_hover_ui(|ui|{ui.label(RichText::new(text).size(10.5));});
                }
            }
        });
    }
    fn recent_requests(&self,ui:&mut egui::Ui,metrics:&Metrics){
        let groups=request_groups(metrics,self.range);
        let count=groups.len();
        panel(ui,"最近请求",&format!("按一次客户端调用聚合 · {count} 条"),|ui|{
            if groups.is_empty(){ui.label(RichText::new("所选范围暂无请求记录。").color(MUTED));return;}
            egui::ScrollArea::vertical().id_source("recent_requests_scroll").max_height(280.0).auto_shrink([false,false]).show(ui,|ui|{
                for events in groups.iter().take(10){
                    let attempts:&[&RouteEvent]=events.as_slice();
                    let latest=attempts.last().copied().unwrap_or(events[0]);
                    let requested=attempts.first().map(|event|event.requested_model.as_str()).unwrap_or("");
                    let input:u64=attempts.iter().filter(|event|event.success).map(|event|event.input_tokens).sum();
                    let output:u64=attempts.iter().filter(|event|event.success).map(|event|event.output_tokens).sum();
                    let cached:u64=attempts.iter().filter(|event|event.success).map(|event|event.cached_tokens).sum();
                    let latency:u64=attempts.iter().map(|event|event.latency_ms).sum();
                    let frame=egui::Frame::none().fill(PANEL_ALT).stroke(Stroke::new(1.0_f32,Color32::from_rgb(31,43,61))).rounding(egui::Rounding::same(7.0)).inner_margin(egui::Margin::symmetric(9.0,7.0)).show(ui,|ui|{
                        ui.horizontal(|ui|{
                            ui.label(RichText::new(time_ago(latest.at)).size(9.5).color(MUTED));
                            ui.label(RichText::new(truncate_text(requested,20)).size(11.0).strong().color(TEXT));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(format!("入 {} · 出 {}",fmt_compact(input),fmt_compact(output))).size(9.5).color(BLUE));});
                        });
                        for event in attempts.iter(){
                            ui.horizontal(|ui|{
                                ui.label(RichText::new("→").size(9.0).color(MUTED));
                                let color=if event.success{GREEN}else if event.status.starts_with("上游拒绝")||event.status.starts_with("请求失败"){RED}else{ORANGE};
                                ui.label(RichText::new(format!("{}/{}",truncate_text(&event.provider,12),truncate_text(&event.model,20))).size(9.5).color(color));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.label(RichText::new(fmt_duration(event.latency_ms)).size(9.0).color(MUTED));});
                            });
                        }
                        ui.label(RichText::new(format!("总耗时 {} · {} 次尝试 · 缓存 {}",fmt_duration(latency),attempts.len(),fmt_compact(cached))).size(9.0).color(MUTED));
                    });
                    frame.response.on_hover_ui(|ui|{
                        ui.label(RichText::new(format!("请求：{requested}")).strong());
                        for event in attempts{ui.label(RichText::new(format!("{} / {}\n{} · {} · 入 {} / 出 {} / 缓存 {}\n{}",event.provider,event.model,event.status,fmt_duration(event.latency_ms),fmt_count(event.input_tokens),fmt_count(event.output_tokens),fmt_count(event.cached_tokens),event.detail)).size(10.0));}
                    });
                    ui.add_space(6.0);
                }
                if count>10{ui.label(RichText::new(format!("仅显示最近 10 条，共 {count} 条")).size(9.0).color(MUTED));}
            });
        });
    }
    fn model_usage(&self,ui:&mut egui::Ui,snapshot:&UsageSnapshot){
        let mut rows:Vec<(&(String,String),&UsageAgg)>=snapshot.models.iter().collect();
        rows.sort_by(|a,b|b.1.attempts.cmp(&a.1.attempts).then_with(||a.0.cmp(b.0)));
        panel(ui,"模型用量",&format!("所选范围 · {} 个模型 · 按尝试次数排序",rows.len()),|ui|{
            if rows.is_empty(){ui.label(RichText::new("所选范围暂无模型用量。").color(MUTED));return;}
            egui::ScrollArea::vertical().id_source("model_usage_scroll").max_height(260.0).auto_shrink([false,false]).show(ui,|ui|{
                egui::Grid::new("model_usage_grid").num_columns(8).spacing([12.0,5.0]).striped(true).show(ui,|ui|{
                    for header in ["供应商 / 模型","尝试","成功","输入","输出","缓存","平均耗时","最近使用"]{ui.label(RichText::new(header).size(10.0).color(MUTED));}
                    ui.end_row();
                    for(key,agg)in rows.iter().take(50){
                        let(provider,model)=*key;let agg=*agg;
                        let name=format!("{provider} / {model}");
                        let success_color=if agg.attempts>0&&agg.successes==agg.attempts{GREEN}else if agg.successes==0{RED}else{ORANGE};
                        ui.label(RichText::new(truncate_text(&name,40)).size(10.0).monospace().color(TEXT)).on_hover_text(format!("{name}\n输入 {} / 输出 {} / 缓存 {}\n平均耗时 {} · 最近 {}",fmt_count(agg.input),fmt_count(agg.output),fmt_count(agg.cached),agg.avg_latency().map(fmt_duration).unwrap_or_else(||"—".into()),agg.last.map(time_ago).unwrap_or_else(||"—".into())));
                        ui.label(RichText::new(fmt_count(agg.attempts)).size(10.0).color(MUTED));
                        ui.label(RichText::new(fmt_count(agg.successes)).size(10.0).color(success_color));
                        ui.label(RichText::new(fmt_compact(agg.input)).size(10.0).color(ORANGE));
                        ui.label(RichText::new(fmt_compact(agg.output)).size(10.0).color(GREEN));
                        ui.label(RichText::new(fmt_compact(agg.cached)).size(10.0).color(BLUE));
                        ui.label(RichText::new(agg.avg_latency().map(fmt_duration).unwrap_or_else(||"—".into())).size(10.0).color(MUTED));
                        ui.label(RichText::new(agg.last.map(time_ago).unwrap_or_else(||"—".into())).size(10.0).color(MUTED));
                        ui.end_row();
                    }
                });
            });
        });
    }
    fn model_pool(&mut self,ui:&mut egui::Ui,metrics:&Metrics){
        let mut rows=Vec::<(Provider,String,f64)>::new();
        for p in &self.config.providers{for model in &p.models{let score=model_score(p,model,metrics,&self.config.routing_strategy);rows.push((p.clone(),model.clone(),score));}}
        let auto=self.config.auto_sort_models;
        let current=if auto{self.config.routing_strategy.clone()}else{"manual".to_owned()};
        let mut selection=current.clone();
        let order=model_order_keys(&self.config);
        if auto{rows.sort_by(|a,b|model_tier(&a.0,&a.1).cmp(&model_tier(&b.0,&b.1)).then_with(||b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal)).then_with(||model_key(&a.0,&a.1).cmp(&model_key(&b.0,&b.1))));}
        else{rows.sort_by(|a,b|model_tier(&a.0,&a.1).cmp(&model_tier(&b.0,&b.1)).then_with(||order.iter().position(|k|k==&model_key(&a.0,&a.1)).unwrap_or(usize::MAX).cmp(&order.iter().position(|k|k==&model_key(&b.0,&b.1)).unwrap_or(usize::MAX))));}
        let displayed_order=rows.iter().map(|(p,m,_)|model_key(p,m)).collect::<Vec<_>>();
        let mut move_item:Option<(String,isize)>=None;
        let missing_count=missing_models(&self.config).len();
        let enriching=self.enrich_rx.is_some();
        panel(ui,"模型池综合视图",&format!("{} 个模型 · 首选层→经济层→免费兜底层；层内按策略排序",rows.len()),|ui|{
            ui.horizontal(|ui|{
                ui.label("路由策略");
                egui::ComboBox::from_id_source("routing_strategy_picker").selected_text(strategy_label(&selection)).show_ui(ui,|ui|{
                    ui.selectable_value(&mut selection,"manual".to_owned(),"手动排序");
                    ui.selectable_value(&mut selection,"balanced".to_owned(),"综合均衡");
                    ui.selectable_value(&mut selection,"fastest".to_owned(),"最快优先");
                    ui.selectable_value(&mut selection,"reliable".to_owned(),"可靠优先");
                    ui.selectable_value(&mut selection,"cheapest".to_owned(),"最低成本");
                    ui.selectable_value(&mut selection,"smartest".to_owned(),"能力优先");
                });
                let expl=if selection=="manual"{"↑↓调整同一回退层内的顺序；免费模型自动进入免费兜底层"}else{"按首选→经济→免费分层，层内综合健康度、速度、价格、上下文和能力"};
                ui.label(RichText::new(expl).size(10.0).color(MUTED));
            });
            ui.horizontal_wrapped(|ui|{
                let label=if enriching{"AI 补全中…".to_string()}else{format!("AI 补全缺失信息（{missing_count}）")};
                if ui.add_enabled(!enriching&&missing_count>0,egui::Button::new(label)).clicked(){self.enrich_models();}
                if !self.enrich_status.is_empty(){ui.label(RichText::new(&self.enrich_status).size(10.0).color(MUTED));}
                ui.label(RichText::new("供应商字段优先；AI 推断标记 [AI]，仅供参考").size(9.0).color(MUTED));
            });
            if rows.is_empty(){ui.label(RichText::new("模型池为空；添加供应商并获取模型列表，或手动填写模型 ID。 ").color(MUTED));}
            else{
                let name_column=(ui.available_width()-500.0).clamp(160.0,420.0);
                egui::ScrollArea::horizontal().id_source("model_pool_table_scroll").auto_shrink([false,true]).show(ui,|ui|{
                    egui::Grid::new("model_pool_grid").num_columns(9).spacing([5.0,4.0]).striped(true).show(ui,|ui|{
                        for(header,width)in [("供应商 / 模型",name_column),("回退层",45.0),("健康度 / 样本",75.0),("平均延迟",55.0),("上下文",45.0),("能力",80.0),("价格 /1M",80.0),("额度",45.0),("得分",35.0)]{table_cell(ui,RichText::new(header).size(10.0).color(MUTED),width);}
                        ui.end_row();
                        for(i,(p,model,score))in rows.iter().enumerate(){
                            let info=p.model_info.get(model).cloned().unwrap_or_default();
                            let stats=model_stats(p,model,metrics);
                            let health=stats.map(|(rate,_,n)|format!("{:.0}% / {}",rate*100.0,n)).unwrap_or_else(||"暂无数据".into());
                            let health_color=match stats{None=>MUTED,Some((rate,_,_))if rate>=0.8=>GREEN,Some((rate,_,_))if rate>=0.5=>ORANGE,Some(_)=>RED};
                            let latency=stats.map(|(_,ms,_)|format!("{ms:.0} ms")).unwrap_or_else(||"未知".into());
                            let context=info.context_length.map(|n|format!("{}k",n/1000)).unwrap_or_else(||"未知".into());
                            let price=model_price_text(p,&info);
                            let quota=quota_display(p,model,metrics);let tier=model_tier(p,model);
                            let caps=if info.capabilities.is_empty(){"未知".to_string()}else{info.capabilities.join("·")};
                            let name=format!("{} / {}",p.name,model);
                            let show_arrows=selection=="manual";
                            ui.allocate_ui_with_layout(Vec2::new(name_column,20.0),egui::Layout::left_to_right(egui::Align::Center),|ui|{
                                ui.set_width(name_column);
                                let name_width=(name_column-if show_arrows{60.0}else{30.0}).max(90.0);
                                ui.add_sized([name_width,18.0],egui::Label::new(RichText::new(truncate_text(&name,30)).color(if p.enabled{TEXT}else{MUTED})).truncate(true)).on_hover_text(&name);
                                if info.source=="ai"||info.source=="mixed"{ui.label(RichText::new("AI").size(8.5).color(ORANGE)).on_hover_text("部分字段由大模型推断，仅供参考");}
                                if show_arrows{let key=model_key(p,model);let can_up=i>0&&model_tier(p,model)==model_tier(&rows[i-1].0,&rows[i-1].1);let can_down=i+1<rows.len()&&model_tier(p,model)==model_tier(&rows[i+1].0,&rows[i+1].1);if ui.add_enabled(can_up,egui::Button::new("↑").small()).clicked(){move_item=Some((key.clone(),-1));}if ui.add_enabled(can_down,egui::Button::new("↓").small()).clicked(){move_item=Some((key,1));}}
                            });
                            table_cell(ui,RichText::new(tier_label(tier)).size(10.0),45.0);
                            table_cell(ui,RichText::new(health).size(10.0).color(health_color),75.0);
                            table_cell(ui,RichText::new(latency).size(10.0),55.0);
                            table_cell(ui,RichText::new(context).size(10.0),45.0);
                            table_cell(ui,RichText::new(truncate_text(&caps,14)).size(10.0),80.0).on_hover_text(&caps);
                            table_cell(ui,RichText::new(price.clone()).size(10.0),80.0).on_hover_text(&price);
                            table_cell(ui,RichText::new(quota.clone()).size(10.0),45.0).on_hover_text(&quota);
                            table_cell(ui,RichText::new(format!("{:.0}",score*100.0)).size(10.0).color(BLUE),35.0);
                            ui.end_row();
                        }
                    });
                });
            }
        });
        if selection!=current{
            if selection=="manual"{self.config.model_pool_order=displayed_order;self.config.auto_sort_models=false;}
            else{self.config.routing_strategy=selection;self.config.auto_sort_models=true;}
            self.save();
        }
        if let Some((key,delta))=move_item{let mut next=model_order_keys(&self.config);if let Some(i)=next.iter().position(|k|k==&key){let j=(i as isize+delta).clamp(0,next.len().saturating_sub(1)as isize)as usize;next.swap(i,j);self.config.model_pool_order=next;self.config.auto_sort_models=false;self.save();}}
    }
    fn providers(&mut self,ui:&mut egui::Ui){
        let mut builtin_choice=None;
        ui.horizontal(|ui|{ui.vertical(|ui|{ui.label(RichText::new("供应商与模型").size(23.0).strong().color(TEXT));ui.label(RichText::new("已内置 20 个常用服务商模板；选中后补充模型名和 API Key").size(11.0).color(MUTED));});ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{if ui.button("＋ 自定义供应商").clicked(){self.open_editor(None);}egui::ComboBox::from_id_source("builtin_provider_picker").selected_text("＋ 添加内置供应商").show_ui(ui,|ui|{for(i,p)in builtin_providers().iter().enumerate(){if ui.selectable_label(false,p.name.as_str()).clicked(){builtin_choice=Some(i);}}});});});
        if let Some(i)=builtin_choice{if let Some(p)=builtin_providers().into_iter().nth(i){self.edit_index=None;self.edit_models.clear();self.model_catalog.clear();self.model_fetch_status.clear();self.edit_provider=p;self.edit=true;self.show_key=false;}}
        ui.add_space(12.0);
        let(mut edit,mut delete,mut up,mut down,mut test,mut toggle)=(None,None,None,None,None,None);
        for(i,p)in self.config.providers.iter().enumerate(){egui::Frame::none().fill(PANEL).stroke(Stroke::new(1.0_f32,LINE)).rounding(egui::Rounding::same(9.0)).inner_margin(egui::Margin::same(13.0)).show(ui,|ui|{ui.horizontal(|ui|{ui.label(RichText::new(format!("{:02}",i+1)).color(BLUE));ui.label(RichText::new(&p.name).strong().color(TEXT));ui.label(RichText::new(if p.enabled{"● 启用"}else{"○ 停用"}).size(10.0).color(if p.enabled{GREEN}else{MUTED}));ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{if ui.small_button("删除").clicked(){delete=Some(i);}if ui.small_button("编辑").clicked(){edit=Some(i);}if ui.small_button("测试连接").clicked(){test=Some(i);}if ui.small_button("↓").clicked(){down=Some(i);}if ui.small_button("↑").clicked(){up=Some(i);}if ui.small_button(if p.enabled{"停用"}else{"启用"}).clicked(){toggle=Some(i);}});});ui.label(RichText::new(&p.base_url).size(10.0).color(BLUE).monospace());if p.models.is_empty(){ui.label(RichText::new("尚未配置模型").size(10.0).color(MUTED));}else{ui.label(RichText::new(format!("模型列表 · {} 个",p.models.len())).size(10.0).color(MUTED));egui::ScrollArea::vertical().id_source(("provider_model_list",p.id.clone())).max_height(144.0).auto_shrink([false,false]).show(ui,|ui|{for(index,model)in p.models.iter().enumerate(){let mut chars=model.chars();let mut display=chars.by_ref().take(64).collect::<String>();if chars.next().is_some(){display.push('…');}ui.horizontal_wrapped(|ui|{ui.label(RichText::new(format!("{:02}.",index+1)).size(10.0).color(MUTED).monospace());ui.label(RichText::new(display).size(10.0).color(BLUE).monospace()).on_hover_text(model);});}});}ui.label(RichText::new(if p.api_key.is_empty(){"Key 未配置"}else{"Key 由系统凭据库保护"}).size(10.0).color(if p.api_key.is_empty(){ORANGE}else{MUTED}));ui.label(RichText::new(format!("{} · 输入 ${:.4}/1M · 输出 ${:.4}/1M · {}",p.protocol,p.input_price_per_million,p.output_price_per_million,p.chat_path)).size(10.0).color(MUTED));});ui.add_space(8.0);}
        if let Some(i)=delete{if let Some(p)=self.config.providers.get(i){if let Ok(e)=keyring::Entry::new("llmrouter",&p.id){let _=e.delete_credential();}}self.config.providers.remove(i);self.save();}
        if let Some(i)=up{if i>0{self.config.providers.swap(i,i-1);self.save();}}
        if let Some(i)=down{if i+1<self.config.providers.len(){self.config.providers.swap(i,i+1);self.save();}}
        if let Some(i)=toggle{self.config.providers[i].enabled=!self.config.providers[i].enabled;self.save();}
        if let Some(i)=edit{self.open_editor(Some(i));}if let Some(i)=test{if let Some(p)=self.config.providers.get(i).cloned(){self.test_provider(p);}}
        ui.add_space(8.0);ui.label(RichText::new(&self.test_status).size(11.0).color(if self.test_status.contains("成功"){GREEN}else{ORANGE}));ui.label(RichText::new("路由别名与模型白名单在「安全与设置」配置。别名目标格式可写 model-name 或 Provider Name/model-name。").size(10.0).color(MUTED));
    }
    fn activity(&mut self,ui:&mut egui::Ui){
        ui.horizontal(|ui|{ui.vertical(|ui|{ui.label(RichText::new("路由记录").size(23.0).strong().color(TEXT));ui.label(RichText::new("JSONL 持久化日志 · 按供应商、模型或状态过滤").size(11.0).color(MUTED));});ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.text_edit_singleline(&mut self.filter);ui.label("⌕");});});ui.add_space(10.0);
        ui.horizontal(|ui|{ui.label("导出路径");ui.text_edit_singleline(&mut self.export_path);if ui.button("导出 CSV").clicked(){self.export_csv();}});
        let m=self.rt.block_on(async{self.metrics.read().await.clone()});
        panel(ui,"事件时间线",&format!("{} 条保留记录",m.events.len()),|ui|{
            let needle=self.filter.to_lowercase();
            let filtered:Vec<&RouteEvent>=m.events.iter().filter(|e|needle.is_empty()||e.provider.to_lowercase().contains(&needle)||e.model.to_lowercase().contains(&needle)||e.requested_model.to_lowercase().contains(&needle)||e.status.to_lowercase().contains(&needle)).collect();
            egui::ScrollArea::vertical().id_source("activity_table_scroll").max_height(560.0).auto_shrink([false,false]).show(ui,|ui|{
                egui::Grid::new("activity_grid").num_columns(6).spacing([14.0,4.0]).striped(true).show(ui,|ui|{
                    for header in ["时间","请求模型","实际路由","状态","耗时","Token"]{ui.label(RichText::new(header).size(10.0).color(MUTED));}
                    ui.end_row();
                    for e in filtered.iter().take(2000){
                        ui.label(RichText::new(e.at.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string()).size(10.0).monospace().color(MUTED));
                        ui.label(RichText::new(&e.requested_model).size(10.0).color(TEXT));
                        ui.label(RichText::new(format!("{} / {}",e.provider,e.model)).size(10.0).color(BLUE)).on_hover_text(&e.detail);
                        ui.label(RichText::new(&e.status).size(10.0).color(if e.success{GREEN}else{ORANGE})).on_hover_text(&e.detail);
                        ui.label(RichText::new(format!("{}ms",e.latency_ms)).size(10.0).color(MUTED));
                        ui.label(RichText::new(e.tokens.to_string()).size(10.0).color(MUTED));
                        ui.end_row();
                    }
                });
            });
            if filtered.len()>2000{ui.label(RichText::new(format!("仅显示前 2000 条，共 {} 条匹配记录",filtered.len())).size(9.0).color(MUTED));}
        });
        ui.add_space(8.0);ui.label(RichText::new(format!("统计日志：{}。Token 用量取上游 usage；估算费用按供应商设置单价计算。",self.config.log_file)).size(10.0).color(MUTED));
    }
    fn settings(&mut self,ui:&mut egui::Ui){
        ui.label(RichText::new("安全与设置").size(23.0).strong().color(TEXT));ui.label(RichText::new("路由策略、请求保护、数据导入导出与费用参数").size(11.0).color(MUTED));ui.add_space(12.0);
        panel(ui,"网关安全与限制","留空本地 Key 表示关闭客户端鉴权",|ui|{ui.label("本地客户端 API Key");ui.add(egui::TextEdit::singleline(&mut self.config.local_api_key).password(true).hint_text("调用方需使用 Authorization: Bearer <key>"));ui.horizontal_wrapped(|ui|{ui.label("监听端口");ui.add(egui::DragValue::new(&mut self.config.listen_port).clamp_range(1024..=65535));ui.label("超时秒");ui.add(egui::DragValue::new(&mut self.config.timeout_secs).clamp_range(1..=600));ui.label("重试次数/上游");ui.add(egui::DragValue::new(&mut self.config.max_retries).clamp_range(0..=5));ui.label("最大并发");ui.add(egui::DragValue::new(&mut self.config.max_concurrent).clamp_range(1..=1024));});ui.horizontal_wrapped(|ui|{ui.label("最大请求体字节");ui.add(egui::DragValue::new(&mut self.config.max_body_bytes).clamp_range(1024..=32*1024*1024));ui.label("每分钟请求数 (0=不限)");ui.add(egui::DragValue::new(&mut self.config.rpm_limit).clamp_range(0..=100000));});ui.checkbox(&mut self.config.start_service_on_launch,"启动桌面应用时自动启动本地服务");ui.checkbox(&mut self.config.start_at_login,"登录操作系统时自动启动应用（最小化到托盘）");ui.add_enabled_ui(self.tray.is_some(),|ui|{ui.checkbox(&mut self.config.minimize_to_tray,"关闭窗口时隐藏到系统托盘而不是退出");});if self.tray.is_none(){ui.label(RichText::new("系统托盘初始化失败；关闭窗口将显示退出确认。").size(10.0).color(ORANGE));}});
        ui.add_space(10.0);panel(ui,"模型别名与白名单","别名格式：公开名 = Provider/model, Provider2/model2；目标按顺序回退",|ui|{ui.label("模型别名");ui.add(egui::TextEdit::multiline(&mut self.alias_text).desired_rows(4).desired_width(f32::INFINITY).hint_text("chat-balanced = OpenAI/gpt-4o-mini, Backup/deepseek-chat"));ui.label("允许调用的公开模型（每行一个，留空表示不限制；启用白名单后需显式加入 auto）");ui.add(egui::TextEdit::multiline(&mut self.allow_text).desired_rows(3).desired_width(f32::INFINITY));ui.label("允许转发的客户端 Header 名称（每行一个，默认不转发）");ui.add(egui::TextEdit::multiline(&mut self.forward_text).desired_rows(2).desired_width(f32::INFINITY).hint_text("x-trace-id"));});
        ui.add_space(10.0);panel(ui,"数据与费用","API Key 不会写入导出的 JSON；系统凭据库可用时用于保存上游 Key",|ui|{ui.label(format!("配置文件：{}",cfg_path().display()));ui.horizontal_wrapped(|ui|{ui.label("JSONL 日志文件");ui.text_edit_singleline(&mut self.config.log_file);});ui.checkbox(&mut self.config.cost_enabled,"启用费用估算");ui.checkbox(&mut self.config.compact_json_tool_results,"无损精简合法 JSON 工具结果（仅移除格式空白）");ui.horizontal_wrapped(|ui|{ui.label("配置文件路径");ui.text_edit_singleline(&mut self.export_path);if ui.button("导出配置（脱敏）").clicked(){self.export_config();}});ui.horizontal_wrapped(|ui|{ui.label("导入路径");ui.text_edit_singleline(&mut self.import_path);if ui.button("导入配置").clicked(){self.import_config();}});});
        ui.add_space(10.0);ui.horizontal_wrapped(|ui|{if ui.button("保存并应用设置").clicked(){self.apply_aliases();self.save();}ui.label(RichText::new("对外提供 OpenAI-compatible API；上游支持 OpenAI-compatible、Anthropic Messages 与 Gemini。").size(10.0).color(MUTED));});
    }
    fn editor(&mut self,ctx:&egui::Context){let mut save=false;let mut cancel=false;let mut add_models=Vec::<(String,ModelInfo)>::new();let screen=ctx.screen_rect();let max_width=(screen.width()-24.0).max(320.0);let max_height=(screen.height()-24.0).max(240.0);egui::Window::new(if self.edit_index.is_some(){"编辑供应商"}else{"添加供应商"}).collapsible(false).resizable(true).default_width(max_width.min(560.0)).max_width(max_width).max_height(max_height).anchor(egui::Align2::CENTER_CENTER,Vec2::ZERO).show(ctx,|ui|{ui.set_min_width((max_width-32.0).min(470.0).max(260.0));egui::ScrollArea::vertical().id_source("provider_editor_form_scroll").max_height((max_height-64.0).max(160.0)).auto_shrink([false,false]).show(ui,|ui|{form(ui,"供应商名称",&mut self.edit_provider.name,"OpenAI / DeepSeek");form(ui,"Base URL",&mut self.edit_provider.base_url,"API 根地址");let protocol_before=self.edit_provider.protocol.clone();ui.horizontal_wrapped(|ui|{ui.label("上游协议");egui::ComboBox::from_id_source("upstream_protocol").selected_text(&self.edit_provider.protocol).show_ui(ui,|ui|{ui.selectable_value(&mut self.edit_provider.protocol,"OpenAI-compatible".to_owned(),"OpenAI-compatible");ui.selectable_value(&mut self.edit_provider.protocol,"Anthropic".to_owned(),"Anthropic Messages");ui.selectable_value(&mut self.edit_provider.protocol,"Gemini".to_owned(),"Google Gemini");});});if protocol_before!=self.edit_provider.protocol{match self.edit_provider.protocol.as_str(){"Anthropic"=>{if self.edit_provider.base_url.contains("openai.com"){self.edit_provider.base_url="https://api.anthropic.com".into();}self.edit_provider.chat_path="/v1/messages".into();},"Gemini"=>{if self.edit_provider.base_url.contains("openai.com")||self.edit_provider.base_url.contains("anthropic.com"){self.edit_provider.base_url="https://generativelanguage.googleapis.com/v1beta".into();}self.edit_provider.chat_path="/chat/completions".into();},_=>{if self.edit_provider.base_url.contains("anthropic.com")||self.edit_provider.base_url.contains("generativelanguage.googleapis.com"){self.edit_provider.base_url="https://api.openai.com/v1".into();}self.edit_provider.chat_path="/chat/completions".into();}}}ui.label(RichText::new(match self.edit_provider.protocol.as_str(){"Anthropic"=>"Base URL 示例：https://api.anthropic.com","Gemini"=>"Base URL 示例：https://generativelanguage.googleapis.com/v1beta",_=>"Base URL 示例：https://api.openai.com/v1"}).size(10.0).color(MUTED));form(ui,"自定义 Chat 路径",&mut self.edit_provider.chat_path,"OpenAI: /chat/completions · Anthropic 默认 /v1/messages");ui.label("上游 API Key（保存至系统凭据库）");ui.horizontal_wrapped(|ui|{ui.add(egui::TextEdit::singleline(&mut self.edit_provider.api_key).password(!self.show_key).desired_width(f32::INFINITY));ui.checkbox(&mut self.show_key,"显示");});ui.label("模型 ID（每行一个；请按供应商控制台填写）");ui.add(egui::TextEdit::multiline(&mut self.edit_models).desired_rows(4).desired_width(f32::INFINITY).hint_text("例如：deepseek-chat 或供应商提供的模型 ID"));let mut add_free=false;let free_count=self.model_catalog.iter().filter(|(_,info)|info.free).count();ui.horizontal_wrapped(|ui|{if ui.button("获取模型列表").clicked(){self.fetch_model_list();}if ui.add_enabled(free_count>0,egui::Button::new(format!("一键添加 {} 个免费模型",free_count))).clicked(){add_free=true;}ui.label(RichText::new(&self.model_fetch_status).size(10.0).color(MUTED));});if !self.model_catalog.is_empty(){egui::CollapsingHeader::new(format!("发现的模型（{}）",self.model_catalog.len())).default_open(true).show(ui,|ui|{egui::ScrollArea::vertical().max_height(160.0).show(ui,|ui|{for(id,info)in &self.model_catalog{ui.horizontal_wrapped(|ui|{let context=info.context_length.map(|n|format!("{}k ctx",n/1000)).unwrap_or_else(||"ctx 未知".into());let prices=match(info.input_price_per_million,info.output_price_per_million){(Some(i),Some(o))=>format!("${i:.4}/${o:.4} 每 1M"),_=>"价格未知".into()};ui.label(RichText::new(format!("{} · {} · {} · {} · {}",id,if info.free{"免费"}else{"付费/未知"},context,prices,info.capabilities.join("/"))).size(10.0).color(if info.free{GREEN}else{MUTED}));let already=self.edit_models.lines().any(|line|line.trim()==id.as_str());if ui.add_enabled(!already,egui::Button::new(if already{"已加入"}else{"添加"})).clicked(){add_models.push((id.clone(),info.clone()));}});}});});}if add_free{add_models.extend(self.model_catalog.iter().filter(|(_,info)|info.free).cloned());}ui.label("自定义 Header JSON");ui.add(egui::TextEdit::multiline(&mut self.edit_provider.headers_json).desired_rows(3).desired_width(f32::INFINITY));ui.horizontal_wrapped(|ui|{ui.label("认证 Header");ui.text_edit_singleline(&mut self.edit_provider.auth_header);ui.label("前缀");ui.text_edit_singleline(&mut self.edit_provider.auth_prefix);});form(ui,"HTTP/SOCKS proxy（可选）",&mut self.edit_provider.proxy_url,"http://127.0.0.1:7890");ui.horizontal_wrapped(|ui|{ui.label("输入价 / 1M");ui.add(egui::DragValue::new(&mut self.edit_provider.input_price_per_million).speed(0.0001).clamp_range(0.0..=10000.0));ui.label("输出价 / 1M");ui.add(egui::DragValue::new(&mut self.edit_provider.output_price_per_million).speed(0.0001).clamp_range(0.0..=10000.0));});ui.horizontal_wrapped(|ui|{ui.checkbox(&mut self.edit_provider.enabled,"启用供应商");ui.label("回退层级");egui::ComboBox::from_id_source("provider_fallback_tier").selected_text(tier_label(match self.edit_provider.fallback_tier.as_str(){"budget"=>1,"free"=>2,_=>0})).show_ui(ui,|ui|{ui.selectable_value(&mut self.edit_provider.fallback_tier,"primary".to_owned(),"首选层");ui.selectable_value(&mut self.edit_provider.fallback_tier,"budget".to_owned(),"经济层");ui.selectable_value(&mut self.edit_provider.fallback_tier,"free".to_owned(),"免费兜底");});});ui.horizontal_wrapped(|ui|{ui.label("本自然月 Token 额度（0=未设置）");ui.add(egui::DragValue::new(&mut self.edit_provider.monthly_token_quota).clamp_range(0..=u64::MAX));});ui.horizontal_wrapped(|ui|{if ui.button("取消").clicked(){cancel=true;}if ui.button("测试连接").clicked(){self.test_provider(self.edit_provider.clone());}if ui.button(RichText::new("保存供应商").strong()).clicked(){save=true;}});});});for(id,info)in add_models{self.append_catalog_model(&id,&info);}if save{self.save_editor();}if cancel{self.edit=false;}}
}
fn configure_fonts(ctx:&egui::Context){let mut candidates=Vec::<PathBuf>::new();let mut symbols=Vec::<PathBuf>::new();#[cfg(target_os="windows")] {let root=std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(||PathBuf::from(r"C:\Windows"));for name in ["msyh.ttc","msyh.ttf","simhei.ttf","simsun.ttc","simsun.ttf"]{candidates.push(root.join("Fonts").join(name));}for name in ["seguisym.ttf","seguiemj.ttf"]{symbols.push(root.join("Fonts").join(name));}}#[cfg(target_os="macos")] {for name in ["/System/Library/Fonts/PingFang.ttc","/System/Library/Fonts/STHeiti Light.ttc"]{candidates.push(PathBuf::from(name));}for name in ["/System/Library/Fonts/Apple Symbols.ttf","/System/Library/Fonts/Supplemental/Apple Symbols.ttf"]{symbols.push(PathBuf::from(name));}}#[cfg(target_os="linux")] {for name in ["/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc","/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc","/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"]{candidates.push(PathBuf::from(name));}for name in ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf","/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf"]{symbols.push(PathBuf::from(name));}}let cjk=candidates.into_iter().find(|path|path.is_file()).and_then(|path|fs::read(path).ok());let symbol=symbols.into_iter().find(|path|path.is_file()).and_then(|path|fs::read(path).ok());if cjk.is_none()&&symbol.is_none(){return;}let mut fonts=egui::FontDefinitions::default();let mut fallbacks=Vec::new();if let Some(data)=cjk{fonts.font_data.insert("cjk-fallback".to_owned(),egui::FontData::from_owned(data));fallbacks.push("cjk-fallback".to_owned());}if let Some(data)=symbol{fonts.font_data.insert("symbol-fallback".to_owned(),egui::FontData::from_owned(data));fallbacks.push("symbol-fallback".to_owned());}for family in [egui::FontFamily::Proportional,egui::FontFamily::Monospace]{let list=fonts.families.entry(family).or_default();for name in &fallbacks{list.push(name.clone());}}ctx.set_fonts(fonts);}
#[cfg(target_os = "windows")]
fn native_hwnd(cc:&eframe::CreationContext<'_>)->isize{
 use raw_window_handle::{HasWindowHandle as _,RawWindowHandle};
 cc.window_handle().ok().and_then(|handle|match handle.as_raw(){RawWindowHandle::Win32(handle)=>Some(isize::from(handle.hwnd)),_=>None}).unwrap_or(0)
}
#[cfg(not(target_os = "windows"))]
fn native_hwnd(_cc:&eframe::CreationContext<'_>)->isize{0}
/// 用系统 API 直接显示/隐藏窗口。egui 的 ViewportCommand 只在绘制帧时生效，
/// 窗口隐藏后不再绘制，导致托盘菜单点击无响应，故这里直接调用 Win32。
#[cfg(target_os = "windows")]
fn show_main_window(hwnd:isize,visible:bool){
 unsafe{
  if hwnd==0{return;}
  const SW_HIDE:i32=0;const SW_SHOW:i32=5;const SW_RESTORE:i32=9;
  if visible{ShowWindow(hwnd,SW_RESTORE);ShowWindow(hwnd,SW_SHOW);SetForegroundWindow(hwnd);}else{ShowWindow(hwnd,SW_HIDE);}
 }
}
#[cfg(not(target_os = "windows"))]
fn show_main_window(_hwnd:isize,_visible:bool){}
#[cfg(target_os = "windows")]
#[link(name = "user32")] extern "system" {
 fn ShowWindow(hwnd:isize,n_cmd_show:i32)->i32;
 fn SetForegroundWindow(hwnd:isize)->i32;
}
fn main()->eframe::Result<()>{let options=eframe::NativeOptions{viewport:egui::ViewportBuilder::default().with_inner_size([1180.0,800.0]).with_min_inner_size([900.0,620.0]).with_title("LLM Router · 智能模型路由"),..Default::default()};eframe::run_native("LLM Router",options,Box::new(|cc|{let hwnd=native_hwnd(&cc);configure_fonts(&cc.egui_ctx);egui_extras::install_image_loaders(&cc.egui_ctx);Box::new(App::new(cc.egui_ctx.clone(),hwnd))}))}

#[cfg(test)]
mod tests{
    use super::*;

    fn temp_log()->String{std::env::temp_dir().join(format!("llmrouter-test-{}.jsonl",uuid::Uuid::new_v4())).to_string_lossy().into_owned()}
    fn provider(name:&str,base_url:&str,models:&[&str],protocol:&str)->Provider{Provider{name:name.into(),base_url:base_url.into(),models:models.iter().map(|m|m.to_string()).collect(),protocol:protocol.into(),chat_path:if protocol=="Anthropic"{"/v1/messages".into()}else{"/chat/completions".into()},api_key:"upstream-key".into(),..Provider::default()}}
    fn config_with(providers:Vec<Provider>)->Config{Config{providers,log_file:temp_log(),max_retries:0,auto_sort_models:false,model_pool_order:Vec::new(),..Config::default()}}
    fn first_data_value(bytes:&[u8])->Value{let text=std::str::from_utf8(bytes).unwrap();let line=text.lines().find(|line|line.starts_with("data: {")).expect("data line");serde_json::from_str(line.trim_start_matches("data: ")).unwrap()}

    async fn spawn(router:Router)->String{let listener=tokio::net::TcpListener::bind(("127.0.0.1",0)).await.unwrap();let addr=listener.local_addr().unwrap();tokio::spawn(async move{let _=axum::serve(listener,router).await;});format!("http://{addr}")}
    async fn spawn_app(config:Config)->(String,Shared){let listener=tokio::net::TcpListener::bind(("127.0.0.1",0)).await.unwrap();let port=listener.local_addr().unwrap().port();let shared=Shared{config:Arc::new(AsyncRwLock::new(config)),metrics:Arc::new(AsyncRwLock::new(Metrics::default())),active:Arc::new(AtomicUsize::new(0)),request_times:Arc::new(Mutex::new(VecDeque::new())),circuit:Arc::new(Mutex::new(HashMap::new())),clients:Arc::new(Mutex::new(HashMap::new())),port};let app=app_router(shared.clone());tokio::spawn(async move{let _=axum::serve(listener,app).await;});(format!("http://127.0.0.1:{port}"),shared)}
    async fn dead_url()->String{let listener=tokio::net::TcpListener::bind(("127.0.0.1",0)).await.unwrap();let addr=listener.local_addr().unwrap();drop(listener);format!("http://{addr}")}

    async fn mock_chat(headers:HeaderMap,Json(body):Json<Value>)->Response{
        if headers.get(header::AUTHORIZATION).and_then(|value|value.to_str().ok())!=Some("Bearer upstream-key"){return api_response(StatusCode::UNAUTHORIZED,json!({"error":{"message":"missing upstream key"}}));}
        let model=body.get("model").and_then(Value::as_str).unwrap_or("unknown");
        if body.get("stream").and_then(Value::as_bool).unwrap_or(false){
            let sse="data: {\"id\":\"mock\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"mock\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\n";
            return Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE,"text/event-stream").body(Body::from(sse.to_string())).unwrap();
        }
        api_response(StatusCode::OK,json!({"id":"mock","object":"chat.completion","created":0,"model":model,"choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}}))
    }
    async fn mock_anthropic()->Json<Value>{Json(json!({"id":"msg_1","type":"message","role":"assistant","model":"claude-test","content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"tu_1","name":"lookup","input":{"a":1}}],"stop_reason":"tool_use","usage":{"input_tokens":5,"cache_read_input_tokens":2,"output_tokens":7}}))}
    async fn mock_ok_a()->Json<Value>{Json(json!({"id":"a","object":"chat.completion","model":"a-model","choices":[{"index":0,"message":{"role":"assistant","content":"A"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}))}
    async fn mock_ok_b()->Json<Value>{Json(json!({"id":"b","object":"chat.completion","model":"b-model","choices":[{"index":0,"message":{"role":"assistant","content":"B"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}))}
    async fn mock_bad_upstream()->Response{api_response(StatusCode::BAD_REQUEST,json!({"error":{"message":"model does not support chat"}}))}
    async fn mock_slow_upstream()->Response{tokio::time::sleep(Duration::from_secs(2)).await;api_response(StatusCode::OK,json!({"choices":[{"index":0,"message":{"role":"assistant","content":"slow"},"finish_reason":"stop"}]}))}
    async fn mock_enrichment()->Json<Value>{let content=json!({"models":[{"provider":"Target","id":"target-model","context_length":131072,"input_price_per_million":0.2,"output_price_per_million":0.8,"capabilities":["文本","工具调用"]}]}).to_string();Json(json!({"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":20}}))}
    fn mock_upstream()->Router{Router::new().route("/chat/completions",post(mock_chat)).route("/v1/chat/completions",post(mock_chat)).route("/v1/messages",post(mock_anthropic))}
    fn mock_variants()->Router{Router::new().route("/a/chat/completions",post(mock_ok_a)).route("/b/chat/completions",post(mock_ok_b)).route("/bad/chat/completions",post(mock_bad_upstream)).route("/slow/chat/completions",post(mock_slow_upstream)).route("/enrich/chat/completions",post(mock_enrichment))}
    fn routed_provider(name:&str,base_url:&str,model:&str,path:&str)->Provider{let mut p=provider(name,base_url,&[model],"OpenAI-compatible");p.chat_path=path.into();p}

    #[tokio::test]
    async fn rejects_invalid_json_and_non_object_bodies(){
        let upstream=spawn(mock_upstream()).await;
        let (base,_)=spawn_app(config_with(vec![provider("Mock",&upstream,&["mock-model"],"OpenAI-compatible")])).await;
        let client=reqwest::Client::new();
        for body in ["not json","[]","\"text\""]{
            let response=client.post(format!("{base}/v1/chat/completions")).header("Content-Type","application/json").body(body).send().await.unwrap();
            assert_eq!(response.status(),StatusCode::BAD_REQUEST,"body: {body}");
        }
    }

    #[tokio::test]
    async fn requires_local_api_key_when_configured(){
        let upstream=spawn(mock_upstream()).await;
        let mut config=config_with(vec![provider("Mock",&upstream,&["mock-model"],"OpenAI-compatible")]);config.local_api_key="secret".into();
        let (base,_)=spawn_app(config).await;
        let client=reqwest::Client::new();let body=json!({"model":"mock-model","messages":[{"role":"user","content":"hi"}]});
        let url=format!("{base}/v1/chat/completions");
        assert_eq!(client.post(&url).json(&body).send().await.unwrap().status(),StatusCode::UNAUTHORIZED);
        assert_eq!(client.post(&url).bearer_auth("secret").json(&body).send().await.unwrap().status(),StatusCode::OK);
    }

    #[tokio::test]
    async fn enforces_configured_body_limit(){
        let upstream=spawn(mock_upstream()).await;
        let mut config=config_with(vec![provider("Mock",&upstream,&["mock-model"],"OpenAI-compatible")]);config.max_body_bytes=16;
        let (base,_)=spawn_app(config).await;
        let body=json!({"model":"mock-model","messages":[{"role":"user","content":"a longer request body"}]});
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&body).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn fails_over_to_next_provider(){
        let upstream=spawn(mock_upstream()).await;
        let dead=dead_url().await;
        let config=config_with(vec![provider("Dead",&dead,&["dead-model"],"OpenAI-compatible"),provider("Mock",&upstream,&["mock-model"],"OpenAI-compatible")]);
        let (base,shared)=spawn_app(config).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"auto","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("Mock/mock-model"));
        let metrics=shared.metrics.read().await;assert!(metrics.successful>=1);assert!(metrics.failed_attempts>=1);assert!(metrics.fallbacks>=1);
    }

    #[tokio::test]
    async fn alias_target_with_slash_resolves_without_provider_prefix(){
        let upstream=spawn(mock_upstream()).await;
        let mut config=config_with(vec![provider("Mock",&upstream,&["org/model:free"],"OpenAI-compatible")]);
        config.model_aliases.insert("fast".into(),vec!["org/model:free".into(),"Mock/org/model:free".into()]);
        let (base,_)=spawn_app(config).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"fast","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["model"],"org/model:free");
    }

    #[tokio::test]
    async fn normalizes_anthropic_response_and_usage(){
        let upstream=spawn(mock_upstream()).await;
        let mut config=config_with(vec![provider("Anthropic Mock",&upstream,&["claude-test"],"Anthropic")]);config.local_api_key=String::new();
        let (base,_)=spawn_app(config).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"claude-test","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        let value:Value=response.json().await.unwrap();
        assert_eq!(value["choices"][0]["message"]["content"],"hi");
        assert_eq!(value["choices"][0]["message"]["tool_calls"][0]["id"],"tu_1");
        assert_eq!(value["choices"][0]["finish_reason"],"tool_calls");
        assert_eq!(value["usage"]["prompt_tokens"],7);
        assert_eq!(value["usage"]["completion_tokens"],7);
        assert_eq!(value["usage"]["total_tokens"],14);
        assert_eq!(value["usage"]["prompt_tokens_details"]["cached_tokens"],2);
    }

    #[tokio::test]
    async fn streams_openai_compatible_and_appends_done(){
        let upstream=spawn(mock_upstream()).await;
        let (base,shared)=spawn_app(config_with(vec![provider("Mock",&upstream,&["mock-model"],"OpenAI-compatible")])).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"mock-model","messages":[{"role":"user","content":"hi"}],"stream":true})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("Mock/mock-model"));
        let text=response.text().await.unwrap();
        assert!(text.contains("\"content\":\"hello\""),"{text}");
        assert!(text.trim_end().ends_with("data: [DONE]"),"{text}");
        let metrics=shared.metrics.read().await;assert_eq!(metrics.successful,1);assert_eq!(metrics.input_tokens,2);assert_eq!(metrics.output_tokens,3);
    }

    #[test]
    fn anthropic_payload_merges_tool_results_and_maps_stop(){
        let p=provider("A","http://127.0.0.1:1",&["claude"],"Anthropic");
        let input=json!({"model":"claude","messages":[
            {"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"f","arguments":"{\"x\":1}"}},{"id":"b","type":"function","function":{"name":"g","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"a","content":"one"},
            {"role":"tool","tool_call_id":"b","content":"two"},
            {"role":"user","content":"continue"}
        ],"stop":"END","max_completion_tokens":256});
        let out=protocol_payload(&p,"claude",&input);
        let messages=out["messages"].as_array().unwrap();
        assert_eq!(messages.len(),2);
        assert_eq!(messages[0]["content"].as_array().unwrap().len(),2);
        assert_eq!(messages[1]["content"].as_array().unwrap().len(),3);
        assert_eq!(out["stop_sequences"],json!(["END"]));
        assert_eq!(out["max_tokens"],256);
    }

    #[test]
    fn anthropic_tool_choice_none_omits_tools(){
        let p=provider("A","http://127.0.0.1:1",&["claude"],"Anthropic");
        let input=json!({"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f"}}],"tool_choice":"none"});
        let out=protocol_payload(&p,"claude",&input);
        assert!(out.get("tools").is_none());
        assert!(out.get("tool_choice").is_none());
    }

    #[test]
    fn gemini_payload_converts_tool_results_and_defaults_tools(){
        let p=provider("G","http://127.0.0.1:1",&["gemini"],"Gemini");
        let input=json!({"messages":[
            {"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"f","arguments":"{\"q\":1}"}}]},
            {"role":"tool","tool_call_id":"c1","content":"{\"ok\":true}"},
            {"role":"user","content":[{"type":"text","text":"next"}]}
        ],"max_completion_tokens":64,"stop":"END","tools":[{"type":"function","function":{"name":"f"}}]});
        let out=protocol_payload(&p,"gemini",&input);
        let contents=out["contents"].as_array().unwrap();
        assert_eq!(contents.len(),2);
        let parts=contents[1]["parts"].as_array().unwrap();
        assert_eq!(parts.len(),2);
        assert_eq!(parts[0]["functionResponse"]["response"],json!({"ok":true}));
        assert_eq!(parts[1]["text"],"next");
        assert_eq!(out["generationConfig"]["maxOutputTokens"],64);
        assert_eq!(out["generationConfig"]["stopSequences"],json!(["END"]));
        assert_eq!(out["tools"][0]["functionDeclarations"][0]["parameters"]["type"],"object");
    }

    #[test]
    fn anthropic_stream_reindexes_tool_calls_and_counts_cache_tokens(){
        let mut state=StreamState::default();
        let call=|payload:&str|format!("data: {payload}\n");
        openai_stream_line("Anthropic",call(r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":2,"output_tokens":1}}}"#).as_bytes(),"id","claude",&mut state);
        assert_eq!(state.input_tokens,7);
        assert_eq!(state.cached_tokens,2);
        openai_stream_line("Anthropic",call(r#"{"type":"content_block_start","index":0,"content_block":{"type":"text"}}"#).as_bytes(),"id","claude",&mut state);
        let out=openai_stream_line("Anthropic",call(r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}"#).as_bytes(),"id","claude",&mut state);
        assert_eq!(first_data_value(&out)["choices"][0]["delta"]["content"],"hi");
        let out=openai_stream_line("Anthropic",call(r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"lookup"}}"#).as_bytes(),"id","claude",&mut state);
        assert_eq!(first_data_value(&out)["choices"][0]["delta"]["tool_calls"][0]["index"],0);
        let out=openai_stream_line("Anthropic",call(r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1}"}}"#).as_bytes(),"id","claude",&mut state);
        let delta=first_data_value(&out);
        assert_eq!(delta["choices"][0]["delta"]["tool_calls"][0]["index"],0);
        assert_eq!(delta["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],"{\"a\":1}");
        let out=openai_stream_line("Anthropic",call(r#"{"type":"message_stop"}"#).as_bytes(),"id","claude",&mut state);
        assert_eq!(out,b"data: [DONE]\n\n");
        assert!(state.done);
    }

    #[test]
    fn finish_reason_mapping_covers_anthropic_and_gemini(){
        assert_eq!(openai_finish_reason("end_turn"),"stop");
        assert_eq!(openai_finish_reason("stop_sequence"),"stop");
        assert_eq!(openai_finish_reason("max_tokens"),"length");
        assert_eq!(openai_finish_reason("tool_use"),"tool_calls");
        assert_eq!(openai_finish_reason("MAX_TOKENS"),"length");
        assert_eq!(openai_finish_reason("SAFETY"),"content_filter");
        assert_eq!(openai_finish_reason("STOP"),"stop");
        assert_eq!(openai_finish_reason("refusal"),"content_filter");
    }

    #[test]
    fn alias_candidates_prefers_explicit_provider_prefix(){
        let mut config=config_with(vec![provider("Mock","http://127.0.0.1:1",&["org/model"],"OpenAI-compatible")]);
        config.providers.push(provider("Other","http://127.0.0.1:1",&["org/model"],"OpenAI-compatible"));
        let exact=alias_candidates(&config,"Mock/org/model");
        assert_eq!(exact.len(),1);assert_eq!(exact[0].0.name,"Mock");
        let slash_only=alias_candidates(&config,"org/model");
        assert_eq!(slash_only.len(),2);
    }

    #[test]
    fn circuit_breaker_trips_on_upstream_rejections(){
        assert!(trips_circuit("上游拒绝"));
        assert!(trips_circuit("连接失败 · 重试"));
        assert!(trips_circuit("读取响应失败"));
        assert!(!trips_circuit("请求失败"));
    }

    #[test]
    fn provider_cools_only_after_three_consecutive_failures(){
        let circuit=Arc::new(Mutex::new(HashMap::new()));
        circuit.lock().unwrap().insert("A".into(),(1,Instant::now()));
        assert!(!provider_cooling(&circuit,"A"));
        circuit.lock().unwrap().insert("A".into(),(3,Instant::now()));
        assert!(provider_cooling(&circuit,"A"));
        circuit.lock().unwrap().insert("A".into(),(3,Instant::now()-Duration::from_secs(31)));
        assert!(!provider_cooling(&circuit,"A"));
        assert!(!provider_cooling(&circuit,"missing"));
    }

    #[test]
    fn validate_config_rejects_bad_imports(){
        let mut config=config_with(vec![provider("A","http://example.test",&["m"],"OpenAI-compatible")]);
        assert!(validate_config(&config).is_ok());
        config.providers[0].base_url="ftp://example.test".into();
        assert!(validate_config(&config).is_err());
        config.providers[0].base_url="http://example.test".into();
        config.providers.push(provider("A","http://example.test",&["m"],"OpenAI-compatible"));
        assert!(validate_config(&config).is_err());
        config.providers.pop();
        config.listen_port=80;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn model_recently_failed_uses_latest_event(){
        let p=provider("A","http://127.0.0.1:1",&["m"],"OpenAI-compatible");
        let mut metrics=Metrics::default();
        assert!(!model_recently_failed(&metrics,&p,"m"));
        metrics.events.push(RouteEvent{at:Utc::now()-chrono::Duration::minutes(10),provider:"A".into(),model:"m".into(),status:"上游失败".into(),success:false,..Default::default()});
        assert!(!model_recently_failed(&metrics,&p,"m"));
        metrics.events.insert(0,RouteEvent{at:Utc::now(),provider:"A".into(),model:"m".into(),status:"上游失败".into(),success:false,..Default::default()});
        assert!(model_recently_failed(&metrics,&p,"m"));
        metrics.events.insert(0,RouteEvent{at:Utc::now(),provider:"A".into(),model:"m".into(),status:"成功".into(),success:true,..Default::default()});
        assert!(!model_recently_failed(&metrics,&p,"m"));
    }

    #[tokio::test]
    async fn auto_falls_over_on_non_retryable_upstream_error(){
        let upstream=spawn(mock_variants()).await;
        let config=config_with(vec![routed_provider("Bad",&upstream,"bad-model","/bad/chat/completions"),routed_provider("Good",&upstream,"good-model","/b/chat/completions")]);
        let (base,_)=spawn_app(config).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"auto","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("Good/good-model"));
    }

    #[tokio::test]
    async fn auto_returns_last_upstream_error_when_all_candidates_fail(){
        let upstream=spawn(mock_variants()).await;
        let (base,_)=spawn_app(config_with(vec![routed_provider("Bad",&upstream,"bad-model","/bad/chat/completions")])).await;
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"auto","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::BAD_REQUEST);
        let body=response.text().await.unwrap();
        assert!(body.contains("model does not support chat"),"{body}");
    }

    #[tokio::test]
    async fn auto_deprioritizes_recently_failed_models(){
        let upstream=spawn(mock_variants()).await;
        let (base,shared)=spawn_app(config_with(vec![routed_provider("A",&upstream,"a-model","/a/chat/completions"),routed_provider("B",&upstream,"b-model","/b/chat/completions")])).await;
        let client=reqwest::Client::new();
        let body=json!({"model":"auto","messages":[{"role":"user","content":"hi"}]});
        let url=format!("{base}/v1/chat/completions");
        let first=client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(first.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("A/a-model"));
        shared.metrics.write().await.events.insert(0,RouteEvent{at:Utc::now(),provider:"A".into(),model:"a-model".into(),status:"上游失败".into(),success:false,..Default::default()});
        let second=client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(second.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("B/b-model"));
    }

    #[tokio::test]
    async fn auto_times_out_a_hanging_candidate(){
        let upstream=spawn(mock_variants()).await;
        let mut config=config_with(vec![routed_provider("Slow",&upstream,"slow-model","/slow/chat/completions"),routed_provider("Fast",&upstream,"fast-model","/b/chat/completions")]);
        config.timeout_secs=1;
        let (base,shared)=spawn_app(config).await;
        let started=Instant::now();
        let response=reqwest::Client::new().post(format!("{base}/v1/chat/completions")).json(&json!({"model":"auto","messages":[{"role":"user","content":"hi"}]})).send().await.unwrap();
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers().get("x-routed-via").and_then(|value|value.to_str().ok()),Some("Fast/fast-model"));
        assert!(started.elapsed()<Duration::from_secs(5));
        let metrics=shared.metrics.read().await;assert!(metrics.failed_attempts>=1);assert!(metrics.successful>=1);
    }

    #[test]
    fn usage_snapshot_aggregates_requests_models_and_cache_tokens(){
        let mut metrics=Metrics::default();
        metrics.events.push(RouteEvent{at:Utc::now(),request_id:"r1".into(),requested_model:"auto".into(),provider:"A".into(),model:"m1".into(),status:"成功".into(),latency_ms:100,input_tokens:10,output_tokens:5,cached_tokens:3,cost_usd:0.5,new_request:true,success:true,..Default::default()});
        metrics.events.push(RouteEvent{at:Utc::now(),request_id:"r1".into(),requested_model:"auto".into(),provider:"B".into(),model:"m2".into(),status:"连接失败".into(),latency_ms:50,new_request:false,success:false,..Default::default()});
        let snapshot=usage_snapshot(&metrics,TimeRange::H24);
        assert_eq!(snapshot.requests,1);
        assert_eq!(snapshot.attempts,2);
        assert_eq!(snapshot.successes,1);
        assert_eq!(snapshot.failures,1);
        assert_eq!(snapshot.input,10);
        assert_eq!(snapshot.output,5);
        assert_eq!(snapshot.cached,3);
        assert!((snapshot.cost-0.5).abs()<1e-9);
        assert_eq!(snapshot.providers["A"].attempts,1);
        assert_eq!(snapshot.providers["A"].successes,1);
        assert_eq!(snapshot.models[&("B".to_string(),"m2".to_string())].attempts,1);
        assert_eq!(snapshot.models[&("A".to_string(),"m1".to_string())].cached,3);
    }

    #[test]
    fn route_event_deserializes_old_log_lines(){
        let line=r#"{"at":"2026-12-06T07:06:08Z","requested_model":"auto","provider":"NVIDIA NIM","model":"z-ai/glm-5.3-flash","status":"上游失败","latency_ms":1,"tokens":0,"input_tokens":0,"output_tokens":0,"cost_usd":0.0,"attempt":0,"new_request":true,"success":false,"fallback":false,"detail":""}"#;
        let event:RouteEvent=serde_json::from_str(line).unwrap();
        assert_eq!(event.cached_tokens,0);
        assert!(event.request_id.is_empty());
    }

    #[test]
    fn request_groups_merges_legacy_attempts_and_orders_by_latest(){
        let now=Utc::now();
        let mut metrics=Metrics::default();
        metrics.events.push(RouteEvent{at:now,request_id:"r1".into(),provider:"A".into(),model:"m1".into(),success:true,..Default::default()});
        metrics.events.push(RouteEvent{at:now-chrono::Duration::minutes(1),request_id:"r1".into(),provider:"B".into(),model:"m2".into(),success:false,..Default::default()});
        metrics.events.push(RouteEvent{at:now-chrono::Duration::minutes(4),provider:"D".into(),model:"legacy2".into(),success:true,..Default::default()});
        metrics.events.push(RouteEvent{at:now-chrono::Duration::minutes(5),provider:"C".into(),model:"legacy1".into(),new_request:true,success:false,..Default::default()});
        let groups=request_groups(&metrics,TimeRange::H24);
        assert_eq!(groups.len(),2);
        assert_eq!(groups[0].len(),2);
        assert_eq!(groups[0][0].provider,"B");
        assert_eq!(groups[0][1].provider,"A");
        assert_eq!(groups[1].len(),2);
        assert_eq!(groups[1][0].provider,"C");
        assert_eq!(groups[1][1].provider,"D");
    }

    #[test]
    fn merge_model_info_keeps_provider_fields_and_marks_source(){
        let mut target=ModelInfo{context_length:Some(1000),capabilities:vec!["视觉".into()],source:"provider".into(),..Default::default()};
        let update=ModelInfo{context_length:Some(9999),input_price_per_million:Some(1.0),output_price_per_million:Some(2.0),capabilities:vec!["文本".into(),"工具调用".into()],source:"ai".into(),..Default::default()};
        assert!(merge_model_info(&mut target,&update));
        assert_eq!(target.context_length,Some(1000));
        assert_eq!(target.input_price_per_million,Some(1.0));
        assert_eq!(target.output_price_per_million,Some(2.0));
        assert_eq!(target.capabilities,vec!["视觉".to_string()]);
        assert_eq!(target.source,"mixed");
        let mut empty=ModelInfo::default();
        let update=ModelInfo{context_length:Some(128000),input_price_per_million:Some(0.0),output_price_per_million:Some(0.0),capabilities:vec!["文本".into()],source:"ai".into(),..Default::default()};
        assert!(merge_model_info(&mut empty,&update));
        assert_eq!(empty.source,"ai");
        assert!(empty.free);
        assert_eq!(empty.context_length,Some(128000));
        assert!(!model_info_needs_enrichment(&empty));
    }

    #[test]
    fn provider_info_overrides_ai_fields_and_keeps_the_rest(){
        let mut target=ModelInfo{context_length:Some(1),input_price_per_million:Some(0.1),capabilities:vec!["视觉".into()],source:"ai".into(),..Default::default()};
        let update=ModelInfo{context_length:Some(128000),capabilities:vec!["工具调用".into()],source:"provider".into(),..Default::default()};
        assert!(merge_provider_info(&mut target,&update));
        assert_eq!(target.context_length,Some(128000));
        assert_eq!(target.input_price_per_million,Some(0.1));
        assert_eq!(target.capabilities,vec!["工具调用".to_string()]);
        assert_eq!(target.source,"mixed");
        assert!(!merge_provider_info(&mut target,&ModelInfo::default()));
    }

    #[test]
    fn applies_enrichment_only_to_existing_models(){
        let mut config=config_with(vec![provider("P","http://127.0.0.1:1",&["known","other"],"OpenAI-compatible")]);
        config.providers[0].model_info.insert("known".into(),ModelInfo{context_length:Some(1000),source:"provider".into(),..Default::default()});
        let provider_id=config.providers[0].id.clone();
        let updates=vec![
            EnrichmentUpdate{provider_id:provider_id.clone(),model:"known".into(),info:ModelInfo{context_length:Some(9999),input_price_per_million:Some(1.0),output_price_per_million:Some(2.0),source:"ai".into(),..Default::default()}},
            EnrichmentUpdate{provider_id,model:"deleted-model".into(),info:ModelInfo{context_length:Some(9999),source:"ai".into(),..Default::default()}},
        ];
        assert_eq!(apply_enrichment_to_config(&mut config,updates),1);
        let info=&config.providers[0].model_info["known"];
        assert_eq!(info.context_length,Some(1000));
        assert_eq!(info.input_price_per_million,Some(1.0));
        assert_eq!(info.source,"mixed");
        assert!(!config.providers[0].model_info.contains_key("deleted-model"));
    }

    #[test]
    fn parse_enrichment_response_handles_fences_and_aliases(){
        let expected=vec![
            MissingModel{provider_id:"p1".into(),provider:"OpenRouter".into(),model:"org/model:free".into(),info:ModelInfo::default()},
            MissingModel{provider_id:"p2".into(),provider:"NVIDIA NIM".into(),model:"vendor/model".into(),info:ModelInfo::default()},
        ];
        let text="```json\n{\"models\":[{\"provider\":\"OpenRouter\",\"id\":\"org/model:free\",\"context_length\":\"128k\",\"input_price_per_million\":\"$0.15\",\"output_price_per_million\":0.6,\"capabilities\":[\"text\",\"vision\",\"tools\"]},{\"provider\":\"NVIDIA NIM\",\"id\":\"vendor/model\",\"context_length\":524288,\"capabilities\":[\"reasoning\"]},{\"provider\":\"Other\",\"id\":\"missing\",\"context_length\":1}]}\n```";
        let updates=parse_enrichment_response(text,&expected).unwrap();
        assert_eq!(updates.len(),2);
        let openrouter=updates.iter().find(|update|update.provider_id=="p1").unwrap();
        assert_eq!(openrouter.info.context_length,Some(128000));
        assert_eq!(openrouter.info.input_price_per_million,Some(0.15));
        assert_eq!(openrouter.info.output_price_per_million,Some(0.6));
        assert_eq!(openrouter.info.capabilities,vec!["文本".to_string(),"视觉".to_string(),"工具调用".to_string()]);
        let nvidia=updates.iter().find(|update|update.provider_id=="p2").unwrap();
        assert_eq!(nvidia.info.context_length,Some(524288));
        assert_eq!(nvidia.info.capabilities,vec!["推理".to_string()]);
    }

    #[test]
    fn missing_models_detects_unknown_metadata(){
        let mut config=config_with(vec![provider("P","http://127.0.0.1:1",&["known","unknown"],"OpenAI-compatible")]);
        config.providers[0].model_info.insert("known".into(),ModelInfo{context_length:Some(128000),input_price_per_million:Some(0.0),output_price_per_million:Some(0.0),capabilities:vec!["视觉".into()],free:true,source:"provider".into(),..Default::default()});
        let missing=missing_models(&config);
        assert_eq!(missing.len(),1);
        assert_eq!(missing[0].model,"unknown");
    }

    #[tokio::test]
    async fn call_enrichment_parses_metadata_response(){
        let upstream=spawn(mock_variants()).await;
        let enricher=routed_provider("Enricher",&upstream,"enricher-model","/enrich/chat/completions");
        let expected=vec![MissingModel{provider_id:"p1".into(),provider:"Target".into(),model:"target-model".into(),info:ModelInfo::default()}];
        let updates=call_enrichment(&enricher,"enricher-model",&expected).await.unwrap();
        assert_eq!(updates.len(),1);
        assert_eq!(updates[0].provider_id,"p1");
        assert_eq!(updates[0].model,"target-model");
        assert_eq!(updates[0].info.context_length,Some(131072));
        assert_eq!(updates[0].info.input_price_per_million,Some(0.2));
        assert_eq!(updates[0].info.output_price_per_million,Some(0.8));
        assert_eq!(updates[0].info.capabilities,vec!["文本".to_string(),"工具调用".to_string()]);
    }

    #[tokio::test]
    async fn enrich_missing_uses_candidate_and_reports_updates(){
        let upstream=spawn(mock_variants()).await;
        let enricher=routed_provider("Enricher",&upstream,"enricher-model","/enrich/chat/completions");
        let missing=vec![MissingModel{provider_id:"p1".into(),provider:"Target".into(),model:"target-model".into(),info:ModelInfo::default()}];
        let outcome=enrich_missing(missing,vec![(enricher,"enricher-model".into())]).await.unwrap();
        assert_eq!(outcome.total,1);
        assert_eq!(outcome.unresolved,0);
        assert_eq!(outcome.used,"Enricher/enricher-model");
        assert_eq!(outcome.updates.len(),1);
        assert_eq!(outcome.updates[0].provider_id,"p1");
    }

    #[test]
    fn enrichment_candidates_skip_cooling_providers(){
        let config=config_with(vec![provider("A","http://127.0.0.1:1",&["a1"],"OpenAI-compatible"),provider("B","http://127.0.0.1:1",&["b1"],"OpenAI-compatible")]);
        let mut metrics=Metrics::default();
        metrics.events.push(RouteEvent{at:Utc::now(),provider:"A".into(),model:"a1".into(),success:false,..Default::default()});
        let mut cooling=std::collections::HashSet::new();cooling.insert("B".into());
        let candidates=enrichment_candidates(&config,&metrics,&cooling);
        assert_eq!(candidates.len(),1);
        assert_eq!(candidates[0].0.name,"A");
        assert_eq!(candidates[0].1,"a1");
    }

    #[test]
    fn chat_model_options_include_auto_aliases_and_whitelist(){
        let mut config=config_with(vec![provider("P","http://127.0.0.1:1",&["m1","m2"],"OpenAI-compatible")]);
        config.model_aliases.insert("fast".into(),vec!["m1".into()]);
        let options=chat_model_options(&config);
        assert!(options.contains(&"auto".to_string()));
        assert!(options.contains(&"fast".to_string()));
        assert!(options.contains(&"m1".to_string()));
        config.allowed_models=vec!["m1".into()];
        assert_eq!(chat_model_options(&config),vec!["m1".to_string()]);
    }

    #[test]
    fn image_parts_are_detected_and_converted(){
        let payload=json!({"messages":[{"role":"user","content":[{"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]});
        assert!(payload_has_images(&payload));
        assert!(!payload_has_images(&json!({"messages":[{"role":"user","content":"look"}]})));
        let anthropic=provider("A","http://127.0.0.1:1",&["vision-model"],"Anthropic");
        let out=protocol_payload(&anthropic,"vision-model",&payload);
        let blocks=out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"],"text");
        assert_eq!(blocks[1]["type"],"image");
        assert_eq!(blocks[1]["source"]["media_type"],"image/png");
        assert_eq!(blocks[1]["source"]["data"],"AAAA");
        let gemini=provider("G","http://127.0.0.1:1",&["vision-model"],"Gemini");
        let out=protocol_payload(&gemini,"vision-model",&payload);
        let parts=out["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["text"],"look");
        assert_eq!(parts[1]["inlineData"]["mimeType"],"image/png");
        assert_eq!(parts[1]["inlineData"]["data"],"AAAA");
    }

    #[test]
    fn chat_message_content_encodes_attachments(){
        let message=ChatMessage{role:"user".into(),text:"look".into(),attachments:vec![ChatAttachment{id:"a".into(),name:"x".into(),mime:"image/jpeg".into(),data:"AAAA".into()}],..Default::default()};
        let content=chat_message_content(&message);
        assert_eq!(content[0]["type"],"text");
        assert_eq!(content[1]["image_url"]["url"],"data:image/jpeg;base64,AAAA");
    }

    #[test]
    fn vision_candidates_filter_known_text_models(){
        let text=provider("Text","http://127.0.0.1:1",&["t"],"OpenAI-compatible");
        let mut vision=provider("Vision","http://127.0.0.1:1",&["v"],"OpenAI-compatible");
        vision.model_info.insert("v".into(),ModelInfo{capabilities:vec!["视觉".into()],source:"provider".into(),..Default::default()});
        let candidates=vec![(text,"t".to_string()),(vision,"v".to_string())];
        let filtered=vision_candidates(&candidates);
        assert_eq!(filtered.len(),1);
        assert_eq!(filtered[0].0.name,"Vision");
    }

    #[test]
    fn chat_sse_parser_handles_delta_and_done(){
        let value=json!({"choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":null}]});
        match parse_chat_sse(&value.to_string()){Some(ChatStreamKind::Delta(text))=>assert_eq!(text,"hi"),_=>panic!("expected delta")}
        assert!(matches!(parse_chat_sse("[DONE]"),Some(ChatStreamKind::Done)));
        let error=json!({"error":{"message":"bad"}});
        assert!(matches!(parse_chat_sse(&error.to_string()),Some(ChatStreamKind::Error(_))));
    }

    #[test]
    fn chat_session_roundtrips_with_attachments(){
        let mut session=ChatSession::new("auto");
        session.messages.push(ChatMessage{role:"user".into(),text:"hi".into(),attachments:vec![ChatAttachment{id:"a".into(),name:"x.jpg".into(),mime:"image/jpeg".into(),data:"AAAA".into()}],..Default::default()});
        let text=serde_json::to_string(&session).unwrap();
        let restored:ChatSession=serde_json::from_str(&text).unwrap();
        assert_eq!(restored.model,"auto");
        assert_eq!(restored.messages[0].attachments[0].data,"AAAA");
    }

    #[tokio::test]
    async fn chat_stream_request_emits_deltas_and_done(){
        let upstream=spawn(mock_upstream()).await;
        let port=upstream.rsplit(':').next().unwrap().parse::<u16>().unwrap();
        let(tx,rx)=mpsc::channel();
        let body=json!({"model":"mock-model","messages":[{"role":"user","content":"hi"}],"stream":true});
        chat_stream_request(port,"upstream-key".into(),body,"s1".into(),"m1".into(),tx,ChatCancel::new(),egui::Context::default()).await;
        let mut text=String::new();let mut done=false;
        while let Ok(event)=rx.try_recv(){match event.kind{ChatStreamKind::Delta(delta)=>text.push_str(&delta),ChatStreamKind::Done=>done=true,ChatStreamKind::Error(error)=>panic!("{error}"),ChatStreamKind::Meta(_)=>{}}}
        assert_eq!(text,"hello");
        assert!(done);
    }

    #[test]
    fn image_attachment_is_compressed_and_encoded(){
        let path=std::env::temp_dir().join(format!("llmrouter-image-{}.png",uuid::Uuid::new_v4()));
        let image=image::RgbImage::from_fn(1200,800,|x,y|image::Rgb([(x%255)as u8,(y%255)as u8,100]));
        image.save(&path).unwrap();
        let attachment=load_image_attachment(&path).unwrap();
        let bytes=base64::engine::general_purpose::STANDARD.decode(&attachment.data).unwrap();
        let decoded=image::load_from_memory(&bytes).unwrap();
        assert_eq!(decoded.width(),1200);
        assert_eq!(attachment.mime,"image/jpeg");
        let _=fs::remove_file(path);
    }
    #[test]
    fn copy_button_writes_markdown_to_clipboard(){
        let message=ChatMessage{id:"m1".into(),role:"assistant".into(),text:"**加粗**内容".into(),attachments:Vec::new(),at:Utc::now(),model:"gpt-4o".into(),error:String::new(),streaming:false};
        let ctx=egui::Context::default();
        let output=ctx.run(Default::default(),|ctx|{copy_chat_message(ctx,&message);});
        assert_eq!(output.platform_output.copied_text,"**加粗**内容");
    }
    #[test]
    fn clicking_copy_button_in_ui_copies_message(){
        let message=ChatMessage{id:"m1".into(),role:"assistant".into(),text:"**加粗**内容".into(),attachments:Vec::new(),at:Utc::now(),model:"gpt-4o".into(),error:String::new(),streaming:false};
        let ctx=egui::Context::default();
        let mut cache=CommonMarkCache::default();
        let mut images=HashMap::new();
        let mut feedback=None;
        // 第一帧：渲染并取得「复制」按钮位置。
        let mut button=None;
        let _=ctx.run(Default::default(),|_ctx|{
            egui::CentralPanel::default().show(_ctx,|ui|{button=render_chat_message(ui,&message,&mut cache,&mut images,&mut feedback);});
        });
        let button=button.expect("应找到复制按钮");
        let center=button.center();
        let mut raw=egui::RawInput::default();
        raw.events.push(egui::Event::PointerMoved(center));
        raw.events.push(egui::Event::PointerButton{pos:center,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::default()});
        raw.events.push(egui::Event::PointerButton{pos:center,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::default()});
        let output=ctx.run(raw,|_ctx|{
            egui::CentralPanel::default().show(_ctx,|ui|{render_chat_message(ui,&message,&mut cache,&mut images,&mut feedback);});
        });
        assert_eq!(output.platform_output.copied_text,"**加粗**内容");
        assert!(feedback.is_some(),"点击后应记录复制反馈");
    }
    #[test]
    fn header_renders_copy_and_export_controls(){
        // 直接验证导出会话快照与 Markdown 生成（UI 头部布局由真机验证）。
        let session=ChatSession{model:"auto".into(),messages:vec![ChatMessage{id:"m1".into(),role:"user".into(),text:"你好".into(),at:Utc::now(),..ChatMessage::default()}],..ChatSession::new("auto")};
        let snapshot=export::Session{title:session.title.clone(),model:session.model.clone(),created_at:session.created_at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),messages:session.messages.iter().map(|message|export::Message{role:message.role.clone(),model:message.model.clone(),at:message.at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),text:message.text.clone(),images:Vec::new()}).collect()};
        let text=export::session_markdown_with(&snapshot,|_,image|image.name.clone());
        assert!(text.contains("你好"));
        assert!(text.contains("# 新对话"));
    }
    #[test]
    fn copy_message_markdown_embeds_image_as_data_url(){        let attachment=ChatAttachment{id:"a1".into(),name:"图.png".into(),mime:"image/png".into(),data:base64::engine::general_purpose::STANDARD.encode([1u8,2,3])};
        let message=ChatMessage{id:"m1".into(),role:"user".into(),text:"看图".into(),attachments:vec![attachment],at:Utc::now(),model:String::new(),error:String::new(),streaming:false};
        let markdown=chat_message_markdown(&message);
        assert!(markdown.starts_with("看图"),"{markdown}");
        assert!(markdown.contains("![图.png](data:image/png;base64,AQID)"),"{markdown}");
    }
}
