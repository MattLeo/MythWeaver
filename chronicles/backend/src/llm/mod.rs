use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
pub mod executor;
pub mod prompt;
pub mod turns;
pub mod memory;
pub mod dice;
pub mod embeddings;
pub mod simulation;
pub mod planner;
pub mod packet;
pub mod chronicler;
pub mod consequences;

#[derive(Clone)]
enum Provider { Anthropic, Compatible { url: String }, Fake }

#[derive(Clone)]
pub struct LlmClient {
    client: Client,
    api_key: String,
    model: String,
    provider: Provider,
    max_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Option<String>,
    pub blocks: Option<Vec<Block>>,
    pub tool_results: Option<Vec<Value>>,
}
impl ChatMessage {
    pub fn user(s: &str) -> Self { Self {role:"user".into(),content:Some(s.into()),blocks:None,tool_results:None} }
    pub fn assistant(s: &str) -> Self { Self {role:"assistant".into(),content:Some(s.into()),blocks:None,tool_results:None} }
    pub fn blocks(blocks: Vec<Block>) -> Self { Self {role:"assistant".into(),content:None,blocks:Some(blocks),tool_results:None} }
    pub fn results(results: Vec<Value>) -> Self { Self {role:"user".into(),content:None,blocks:None,tool_results:Some(results)} }
}
/// Opaque provider block: preserve every field (including signatures and
/// redacted data) across the durable checkpoint and subsequent API requests.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Block(Value);
impl std::fmt::Debug for Block {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.debug_struct("Block").field("kind",&self.kind()).finish_non_exhaustive()
    }
}
impl Block {
    fn kind(&self)->&str{self.0["type"].as_str().unwrap_or("")}
    fn text(&self)->Option<&str>{
        if self.kind()=="text"{self.0["text"].as_str()}else{None}
    }
    fn tool_call(&self)->Option<ToolCall>{
        if self.kind()!="tool_use"{return None;}
        Some(ToolCall{id:self.0["id"].as_str()?.into(),name:self.0["name"].as_str()?.into(),input:self.0.get("input")?.clone()})
    }
    fn is_thinking(&self)->bool{matches!(self.kind(),"thinking"|"redacted_thinking")}
    fn missing_thinking_fields(&self)->bool{
        match self.kind(){
            "thinking"=>!self.0["thinking"].is_string()||!self.0["signature"].as_str().is_some_and(|v|!v.is_empty()),
            "redacted_thinking"=>!self.0["data"].as_str().is_some_and(|v|!v.is_empty()),
            _=>false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall { pub id: String, pub name: String, pub input: Value }
#[derive(Debug, Clone)]
pub struct Completion { pub blocks: Vec<Block>, pub stop_reason: String }
impl Completion {
    pub fn text(&self) -> String { self.blocks.iter().filter_map(Block::text).collect::<Vec<_>>().join("\n") }
    pub fn calls(&self) -> Vec<ToolCall> {
        self.blocks.iter().filter_map(Block::tool_call).collect()
    }
}
impl LlmClient {
    pub fn from_env() -> Result<Self> {
        let kind=std::env::var("LLM_PROVIDER").unwrap_or_else(|_|"anthropic".into());
        let (provider, key_var, default_url)=match kind.as_str() {
            "fake" => (Provider::Fake,"LLM_API_KEY",""),
            "anthropic" => (Provider::Anthropic,"ANTHROPIC_API_KEY",""),
            "openai" => (Provider::Compatible{url:String::new()},"OPENAI_API_KEY","https://api.openai.com/v1/chat/completions"),
            "openrouter" => (Provider::Compatible{url:String::new()},"OPENROUTER_API_KEY","https://openrouter.ai/api/v1/chat/completions"),
            "gemini" => (Provider::Compatible{url:String::new()},"GEMINI_API_KEY","https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"),
            "ollama" | "compatible" => (Provider::Compatible{url:String::new()},"LLM_API_KEY","http://127.0.0.1:11434/v1/chat/completions"),
            _ => return Err(anyhow!("Unknown LLM_PROVIDER: {}",kind)),
        };
        let provider=match provider { Provider::Compatible{..} => Provider::Compatible{url:std::env::var("LLM_ENDPOINT").unwrap_or_else(|_|default_url.into())}, p=>p };
        let api_key=std::env::var(key_var).unwrap_or_default();
        if api_key.is_empty() && !matches!(kind.as_str(),"ollama"|"compatible"|"fake") {return Err(anyhow!("{} must be set",key_var));}
        let model=if kind=="fake" {"offline-test".into()} else {std::env::var("LLM_MODEL").context("Set LLM_MODEL to a model supported by LLM_PROVIDER")?};
        let max_tokens=std::env::var("LLM_MAX_TOKENS").ok().and_then(|v|v.parse().ok()).unwrap_or(2048);
        Ok(Self{client:Client::builder().timeout(Duration::from_secs(120)).build()?,api_key,model,provider,max_tokens})
    }
    pub fn for_role(&self, env: &str) -> Self {
        let mut c=self.clone();
        if let Ok(model)=std::env::var(env) {if !model.is_empty(){c.model=model;}}
        c
    }
    pub async fn complete(&self, rules:&str, context:&str, messages:&[ChatMessage], tools:&[Value]) -> Result<Completion> {
        let response=match &self.provider {
            Provider::Fake => return Ok(fake_completion(rules,messages)),
            Provider::Anthropic => {
                let (msgs,recover_legacy)=anthropic_messages(messages,&self.model)?;
                let system=if context.is_empty(){json!(rules)}else{json!([{"type":"text","text":rules,"cache_control":{"type":"ephemeral"}},{"type":"text","text":context}])};
                let mut body=json!({"model":self.model,"max_tokens":self.max_tokens,"system":system,"messages":msgs});
                if recover_legacy {
                    tracing::warn!(model=%self.model,"Resuming legacy checkpoint without missing thinking data; existing tool results retained");
                    body["thinking"]=json!({"type":"disabled"});
                }
                if !tools.is_empty(){body["tools"]=json!(tools.iter().map(|t|json!({"name":t["function"]["name"],"description":t["function"]["description"],"input_schema":t["function"]["parameters"]})).collect::<Vec<_>>());}
                self.client.post("https://api.anthropic.com/v1/messages").header("x-api-key",&self.api_key).header("anthropic-version","2023-06-01").json(&body).send().await?
            }
            Provider::Compatible{url}=>{
                let mut msgs=vec![json!({"role":"system","content":format!("{}\n\n{}",rules,context)})];
                for m in messages {
                    if let Some(r)=&m.tool_results {for t in r {msgs.push(json!({"role":"tool","tool_call_id":t["tool_use_id"],"content":t["content"]}));}}
                    else if let Some(b)=&m.blocks {
                        let text=b.iter().filter_map(Block::text).collect::<Vec<_>>().join("\n");
                        let calls:Vec<_>=b.iter().filter_map(Block::tool_call).map(|v|json!({"id":v.id,"type":"function","function":{"name":v.name,"arguments":v.input.to_string()}})).collect();
                        let mut msg=json!({"role":"assistant","content":text});
                        if !calls.is_empty(){msg["tool_calls"]=json!(calls);}
                        msgs.push(msg);
                    } else {msgs.push(json!({"role":m.role,"content":m.content.as_deref().unwrap_or("")}));}
                }
                let mut body=json!({"model":self.model,"max_tokens":self.max_tokens,"messages":msgs});
                if !tools.is_empty(){body["tools"]=json!(tools);}
                let mut request=self.client.post(url.as_str()).json(&body);
                if !self.api_key.is_empty(){request=request.bearer_auth(&self.api_key);}
                request.send().await?
            }
        };
        let status=response.status();
        if !status.is_success(){
            // Keep the public turn error generic; record only a bounded diagnostic
            // locally, never the request payload, headers, or full response body.
            let request_id=response.headers().get("request-id")
                .or_else(||response.headers().get("x-request-id"))
                .and_then(|v|v.to_str().ok()).unwrap_or("").to_owned();
            let detail=match response.json::<Value>().await {
                Ok(body)=>provider_error_detail(&body,&self.api_key),
                Err(_)=>"No structured error message returned".to_string(),
            };
            let provider=match &self.provider {
                Provider::Anthropic=>"anthropic",
                Provider::Compatible{..}=>"openai-compatible",
                Provider::Fake=>"fake",
            };
            tracing::warn!(provider,model=%self.model,status=%status,
                request_id=%request_id,tool_count=tools.len(),detail=%detail,
                "LLM request rejected");
            return Err(anyhow!("LLM provider returned HTTP {} (see backend terminal for details)",status));
        }
        let body:Value=response.json().await?;
        let completion=match &self.provider {
            Provider::Fake=>unreachable!(),
            Provider::Anthropic=>Completion{blocks:serde_json::from_value(body["content"].clone())?,stop_reason:body["stop_reason"].as_str().unwrap_or("").into()},
            Provider::Compatible{..}=>{
                let choice=&body["choices"][0]; let m=&choice["message"];
                let mut blocks=vec![];
                if let Some(t)=m["content"].as_str(){blocks.push(Block(json!({"type":"text","text":t})));}
                if let Some(calls)=m["tool_calls"].as_array(){for c in calls {blocks.push(Block(json!({"type":"tool_use","id":c["id"].as_str().context("missing tool ID")?,"name":c["function"]["name"].as_str().context("missing tool name")?,"input":serde_json::from_str::<Value>(c["function"]["arguments"].as_str().context("missing tool arguments")?)?})));}}
                Completion{blocks,stop_reason:choice["finish_reason"].as_str().unwrap_or("").into()}
            }
        };
        if matches!(completion.stop_reason.as_str(),"length"|"max_tokens"|"content_filter"|"refusal"){return Err(anyhow!("Incomplete model response: {}",completion.stop_reason));}
        if completion.blocks.is_empty(){return Err(anyhow!("Empty model response"));}
        Ok(completion)
    }
    pub async fn text(&self,rules:&str,input:&str)->Result<String>{
        let r=self.complete(rules,"",&[ChatMessage::user(input)],&[]).await?;
        if !r.calls().is_empty(){return Err(anyhow!("Text-only model attempted tool use"));}
        let text=r.text(); if text.trim().is_empty(){return Err(anyhow!("Empty narrative"));} Ok(text)
    }
}


/// Old checkpoints lost the signed fields irreversibly. Haiku 5.5 allows
/// thinking to be disabled, so omit all thinking blocks for that interrupted
/// turn only. Leave calls/results intact and never invent signatures or replay
/// committed mutations. Other models fail closed rather than guessing support.
fn anthropic_messages(messages:&[ChatMessage],model:&str)->Result<(Vec<Value>,bool)>{
    let legacy=messages.iter().filter_map(|m|m.blocks.as_ref()).flatten().any(Block::missing_thinking_fields);
    if legacy&&!model.starts_with("claude-haiku-5-5"){
        return Err(anyhow!("Legacy checkpoint is missing signed thinking data. Inspect committed actions before abandoning this turn, or resume with a compatible model."));
    }
    let mut msgs=Vec::with_capacity(messages.len());
    for m in messages{
        if let Some(r)=&m.tool_results{msgs.push(json!({"role":"user","content":r}));}
        else if let Some(b)=&m.blocks{
            let blocks:Vec<&Block>=b.iter().filter(|v|!legacy||!v.is_thinking()).collect();
            if blocks.is_empty(){return Err(anyhow!("Legacy checkpoint contains an empty assistant message after removing unavailable thinking data"));}
            msgs.push(json!({"role":"assistant","content":blocks}));
        }else{msgs.push(json!({"role":m.role,"content":m.content.as_deref().unwrap_or("")}));}
    }
    Ok((msgs,legacy))
}

// Extract only the conventional error message and redact the configured key.
// Providers may include user-supplied text in errors; never log their full body.
fn provider_error_detail(body:&Value,key:&str)->String{
    let msg=body.pointer("/error/message").and_then(Value::as_str)
        .or_else(||body.get("message").and_then(Value::as_str))
        .or_else(||body.get("error").and_then(Value::as_str))
        .unwrap_or("No structured error message returned");
    let msg=if key.is_empty(){msg.to_owned()}else{msg.replace(key,"[REDACTED]")};
    msg.chars().filter(|c|!c.is_control()).take(1000).collect()
}

// Offline predictable fixture for smoke tests; not intended as a storyteller.
fn fake_completion(rules:&str,messages:&[ChatMessage])->Completion {
    let text=if rules.contains("non-mutating D&D director"){
        r#"{"intent":"other","situation":"Offline test scene","action":{"type":"narrate"}}"#
    }else if rules.contains("background chronicler"){
        r#"{"facts":[],"consequences":[]}"#
    }else if rules.contains("historical chapter"){
        "The test scenes passed without changes."
    }else{
        let _=messages;
        "The lantern flickers in the quiet room. The world waits for your next move."
    };
    Completion{blocks:vec![Block(json!({"type":"text","text":text}))],stop_reason:"end_turn".into()}
}
#[cfg(test)] mod fake_tests {
    use super::*;
    #[test] fn offline_roles(){let r=fake_completion("non-mutating D&D director",&[]);assert!(serde_json::from_str::<Value>(&r.text()).is_ok());assert_eq!(fake_completion("background chronicler",&[]).text(),r#"{"facts":[],"consequences":[]}"#);}
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[test]
    fn provider_errors_redact_key_and_bound_message(){
        assert_eq!(provider_error_detail(&json!({"error":{"message":"Invalid secret-key\n"}}),"secret-key"),"Invalid [REDACTED]");
        assert_eq!(provider_error_detail(&json!({"error":{"message":"x".repeat(1500)}}),""), "x".repeat(1000));
        assert_eq!(provider_error_detail(&json!({"unrelated":"private"}),""),"No structured error message returned");
    }
}

#[cfg(test)]
mod thinking_tests{
    use super::*;
    fn checkpoint(blocks:Value)->Vec<ChatMessage>{
        let messages=vec![ChatMessage::user("fixture"),ChatMessage::blocks(serde_json::from_value(blocks).unwrap()),ChatMessage::results(vec![json!({"type":"tool_result","tool_use_id":"toolu_test","content":"ok"})])];
        serde_json::from_str(&serde_json::to_string(&messages).unwrap()).unwrap()
    }
    #[test]
    fn signed_blocks_roundtrip_without_modification(){
        let blocks=json!([{"type":"thinking","thinking":"","signature":"fixture-signature"},{"type":"redacted_thinking","data":"fixture-data"},{"type":"text","text":"Visible text","citations":null},{"type":"tool_use","id":"toolu_test","name":"query_location","input":{"identifier":"test"}}]);
        let messages=checkpoint(blocks.clone());
        let (out,legacy)=anthropic_messages(&messages,"claude-haiku-5-5").unwrap();
        assert!(!legacy);
        assert_eq!(out[1]["content"],blocks);
        let completion=Completion{blocks:messages[1].blocks.clone().unwrap(),stop_reason:"tool_use".into()};
        assert_eq!(completion.text(),"Visible text");assert_eq!(completion.calls()[0].id,"toolu_test");
    }
    #[test]
    fn legacy_haiku_recovery_preserves_tool_receipts(){
        let blocks=json!([{"type":"thinking"},{"type":"redacted_thinking"},{"type":"tool_use","id":"toolu_test","name":"query_location","input":{"identifier":"test"}}]);
        let messages=checkpoint(blocks.clone());
        let (out,legacy)=anthropic_messages(&messages,"claude-haiku-5-5").unwrap();
        assert!(legacy);
        assert_eq!(out[1]["content"],json!([blocks[2].clone()]));
        assert_eq!(out[2]["content"][0]["tool_use_id"],"toolu_test");
        assert_eq!(serde_json::to_value(&messages[1].blocks).unwrap(),blocks);
        assert!(anthropic_messages(&messages,"other-model").is_err());
    }
}
