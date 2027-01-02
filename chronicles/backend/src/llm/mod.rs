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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    #[serde(rename="type")] pub kind: String,
    #[serde(skip_serializing_if="Option::is_none")] pub text: Option<String>,
    #[serde(skip_serializing_if="Option::is_none")] pub id: Option<String>,
    #[serde(skip_serializing_if="Option::is_none")] pub name: Option<String>,
    #[serde(skip_serializing_if="Option::is_none")] pub input: Option<Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall { pub id: String, pub name: String, pub input: Value }
#[derive(Debug, Clone)]
pub struct Completion { pub blocks: Vec<Block>, pub stop_reason: String }
impl Completion {
    pub fn text(&self) -> String { self.blocks.iter().filter_map(|b|b.text.as_deref()).collect::<Vec<_>>().join("\n") }
    pub fn calls(&self) -> Vec<ToolCall> {
        self.blocks.iter().filter(|b|b.kind=="tool_use").filter_map(|b|Some(ToolCall{id:b.id.clone()?,name:b.name.clone()?,input:b.input.clone()?})).collect()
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
                let msgs:Vec<Value>=messages.iter().map(|m|{
                    if let Some(r)=&m.tool_results {json!({"role":"user","content":r})}
                    else if let Some(b)=&m.blocks {json!({"role":"assistant","content":b})}
                    else {json!({"role":m.role,"content":m.content.as_deref().unwrap_or("")})}
                }).collect();
                let system=if context.is_empty(){json!(rules)}else{json!([{"type":"text","text":rules,"cache_control":{"type":"ephemeral"}},{"type":"text","text":context}])};
                let mut body=json!({"model":self.model,"max_tokens":self.max_tokens,"system":system,"messages":msgs});
                if !tools.is_empty(){body["tools"]=json!(tools.iter().map(|t|json!({"name":t["function"]["name"],"description":t["function"]["description"],"input_schema":t["function"]["parameters"]})).collect::<Vec<_>>());}
                self.client.post("https://api.anthropic.com/v1/messages").header("x-api-key",&self.api_key).header("anthropic-version","2023-06-01").json(&body).send().await?
            }
            Provider::Compatible{url}=>{
                let mut msgs=vec![json!({"role":"system","content":format!("{}\n\n{}",rules,context)})];
                for m in messages {
                    if let Some(r)=&m.tool_results {for t in r {msgs.push(json!({"role":"tool","tool_call_id":t["tool_use_id"],"content":t["content"]}));}}
                    else if let Some(b)=&m.blocks {
                        let text=b.iter().filter_map(|v|v.text.as_deref()).collect::<Vec<_>>().join("\n");
                        let calls:Vec<_>=b.iter().filter(|v|v.kind=="tool_use").map(|v|json!({"id":v.id,"type":"function","function":{"name":v.name,"arguments":v.input.as_ref().map(Value::to_string).unwrap_or_else(||"{}".into())}})).collect();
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
                if let Some(t)=m["content"].as_str(){blocks.push(Block{kind:"text".into(),text:Some(t.into()),id:None,name:None,input:None});}
                if let Some(calls)=m["tool_calls"].as_array(){for c in calls {blocks.push(Block{kind:"tool_use".into(),text:None,id:Some(c["id"].as_str().context("missing tool ID")?.into()),name:Some(c["function"]["name"].as_str().context("missing tool name")?.into()),input:Some(serde_json::from_str(c["function"]["arguments"].as_str().context("missing tool arguments")?)?)});}}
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
    Completion{blocks:vec![Block{kind:"text".into(),text:Some(text.into()),id:None,name:None,input:None}],stop_reason:"end_turn".into()}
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
