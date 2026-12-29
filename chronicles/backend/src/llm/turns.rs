//! Durable, single-writer DM orchestration. A checkpoint precedes each mutation.
//! Interrupted mutations fail closed rather than being replayed automatically.
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;
use crate::{AppState,db::{campaign,player,time,combat,shop},models::{SendMessageRequest,GameState},tools};
use super::{ChatMessage,ToolCall,dice::{self,RollRequest},executor,memory,prompt};

const MAX_ITERATIONS:usize=10;
#[derive(Clone, Serialize, Deserialize)]
struct Checkpoint {
    rules:String,
    context:String,
    messages:Vec<ChatMessage>,
    queue:Vec<ToolCall>,
    results:Vec<Value>,
    roll:Option<RollRequest>,
    iterations:usize,
    tools_used:Vec<String>,
}
#[derive(sqlx::FromRow)]
struct Turn {id:String,session_id:String,input:String,status:String,checkpoint:String,response:Option<String>}

async fn save(pool:&SqlitePool,id:&str,cp:&Checkpoint,status:&str)->Result<()> {
    sqlx::query("UPDATE ai_turns SET status=?,checkpoint=? WHERE id=?").bind(status).bind(serde_json::to_string(cp)?).bind(id).execute(pool).await?;
    Ok(())
}
async fn active(pool:&SqlitePool,id:&str)->Result<Option<Turn>>{
    Ok(sqlx::query_as("SELECT id,session_id,input,status,checkpoint,response FROM ai_turns WHERE campaign_id=? AND status IN ('running','executing','waiting_roll')").bind(id).fetch_optional(pool).await?)
}
pub async fn pending(pool:&SqlitePool,id:&str)->Result<Value>{
    let Some(t)=active(pool,id).await? else{return Ok(Value::Null)};
    let cp:Checkpoint=serde_json::from_str(&t.checkpoint)?;
    Ok(json!({"turn_id":t.id,"status":t.status,"session_id":t.session_id,"input":t.input,"roll":cp.roll}))
}
pub async fn game_state(pool:&SqlitePool,id:&str)->Result<GameState>{
    if combat::get_active_encounter(pool,id).await?.is_some(){Ok(GameState::Combat)}
    else if shop::get_active_shop(pool,id).await?.is_some(){Ok(GameState::Shopping)}
    else {Ok(GameState::Exploration)}
}
fn result(call:&ToolCall,value:Value)->Value{
    let failed=value.get("error").is_some();
    json!({"type":"tool_result","tool_use_id":call.id,"content":value.to_string(),"is_error":failed})
}
fn validate_schema(schema:&Value,v:&Value)->Result<()> {
    if let Some(kind)=schema["type"].as_str() {
        let valid=match kind{"object"=>v.is_object(),"array"=>v.is_array(),"string"=>v.is_string(),"integer"=>v.as_i64().is_some(),"number"=>v.is_number(),"boolean"=>v.is_boolean(),_=>true};
        if !valid{return Err(anyhow!("Expected {}",kind));}
    }
    if let Some(values)=schema["enum"].as_array(){if !values.contains(v){return Err(anyhow!("Value outside allowed enum"));}}
    if let Some(req)=schema["required"].as_array(){for key in req.iter().filter_map(Value::as_str){if v.get(key).is_none(){return Err(anyhow!("Missing field {}",key));}}}
    if let Some(obj)=v.as_object(){if let Some(props)=schema["properties"].as_object(){for (key,value) in obj {if let Some(s)=props.get(key){validate_schema(s,value).with_context(||key.clone())?;}}}}
    if let Some(arr)=v.as_array(){if schema.get("items").is_some(){for x in arr{validate_schema(&schema["items"],x)?;}}}
    Ok(())
}
fn specs(state:&GameState)->Vec<Value>{let mut t=tools::tools_for_state(state);if *state==GameState::Exploration{t.extend(tools::narrative_tools());}t}
fn check_tool(specs:&[Value],call:&ToolCall)->Result<()> {
    let spec=specs.iter().find(|s|s["function"]["name"].as_str()==Some(call.name.as_str())).ok_or_else(||anyhow!("Tool not allowed in current state: {}",call.name))?;
    validate_schema(&spec["function"]["parameters"],&call.input)?;
    if call.name=="award_experience" && !call.input["amount"].as_i64().map(|n|(1..=1500).contains(&n)).unwrap_or(false){return Err(anyhow!("XP out of allowed range"));}
    if call.name=="advance_time" && !call.input["steps"].as_i64().map(|n|(1..=80).contains(&n)).unwrap_or(false){return Err(anyhow!("Time steps out of range"));}
    Ok(())
}
async fn check_ownership(pool:&SqlitePool,id:&str,call:&ToolCall)->Result<()> {
    for (key,table) in [("npc_id","npcs"),("location_id","locations"),("connected_to","locations"),("item_id","items"),("companion_id","companions"),("ability_id","abilities")] {
        if let Some(value)=call.input[key].as_str(){
            let exists: i64=sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {} WHERE id=? AND campaign_id=?",table)).bind(value).bind(id).fetch_one(pool).await?;
            if exists==0{return Err(anyhow!("Unknown or foreign {}",key));}
        }
    }
    Ok(())
}
async fn execute(pool:&SqlitePool,id:&str,call:&ToolCall)->Result<Value>{
    match call.name.as_str(){
        "update_thread"=>{
            let title=call.input["title"].as_str().context("title")?;
            let description=call.input["description"].as_str().context("description")?;
            let status=call.input["status"].as_str().context("status")?;
            sqlx::query("INSERT INTO narrative_threads(id,campaign_id,title,description,status) VALUES(?,?,?,?,?) ON CONFLICT(campaign_id,title) DO UPDATE SET description=excluded.description,status=excluded.status").bind(Uuid::new_v4().to_string()).bind(id).bind(title).bind(description).bind(status).execute(pool).await?;
            Ok(json!({"title":title,"status":status}))
        }
        "schedule_development"=>{
            let day:Option<i64>=sqlx::query_scalar("SELECT current_day FROM campaign_time WHERE campaign_id=?").bind(id).fetch_optional(pool).await?;
            let due=call.input["due_day"].as_i64().context("due_day")?;
            if due<=day.unwrap_or(1){return Err(anyhow!("Development must be scheduled for a future day"));}
            let event_id=Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO scheduled_developments(id,campaign_id,due_day,description) VALUES(?,?,?,?)").bind(&event_id).bind(id).bind(due).bind(call.input["description"].as_str().context("description")?).execute(pool).await?;
            Ok(json!({"id":event_id,"due_day":due}))
        }
        "surface_development"=>{
            let event_id=call.input["id"].as_str().context("id")?;
            let done=sqlx::query("UPDATE scheduled_developments SET surfaced=1 WHERE id=? AND campaign_id=? AND surfaced=0 AND due_day<=(SELECT current_day FROM campaign_time WHERE campaign_id=?)").bind(event_id).bind(id).bind(id).execute(pool).await?;
            if done.rows_affected()!=1{return Err(anyhow!("Development not due or already surfaced"));}
            Ok(json!({"surfaced":event_id}))
        }
        _=>executor::execute_tool(pool,id,&call.name,&call.input).await
    }
}
fn mutates(name:&str)->bool{!name.starts_with("query_") && name!="get_session_summaries" && name!="request_roll"}

pub async fn run(state:&AppState,req:SendMessageRequest)->Result<Value>{
    let _lock=state.dm_lock.lock().await;
    let pool=&state.pool;let cid=&req.campaign_id;let sid=&req.session_id;
    let session:Option<i64>=sqlx::query_scalar("SELECT is_active FROM sessions WHERE id=? AND campaign_id=?").bind(sid).bind(cid).fetch_optional(pool).await?;
    if session!=Some(1){return Err(anyhow!("Session is not active for this campaign"));}
    let p=player::get_player_by_campaign(pool,cid).await?.context("Player not found")?;
    let existing=if let Some(id)=&req.request_id{
        sqlx::query_as::<_,Turn>("SELECT id,session_id,input,status,checkpoint,response FROM ai_turns WHERE id=? AND campaign_id=?").bind(id).bind(cid).fetch_optional(pool).await?
    }else{None};
    if let Some(t)=&existing {
        if t.session_id!=*sid{return Err(anyhow!("Turn belongs to another session"));}
        if t.status=="complete" {
            if req.roll_result.is_none() && t.input!=req.content{return Err(anyhow!("Request ID reused with different input"));}
            return Ok(serde_json::from_str(t.response.as_deref().context("Missing turn response")?)?);
        }
    }
    let pending=if existing.is_some(){existing}else{active(pool,cid).await?};
    let (id,mut cp)=if let Some(t)=pending {
        if t.session_id!=*sid{return Err(anyhow!("Finish the pending turn in its original session"));}
        let mut cp:Checkpoint=serde_json::from_str(&t.checkpoint)?;
        if t.status=="executing"{return Err(anyhow!("An interrupted tool may have changed game state. Inspect the campaign before abandoning this turn."));}
        if let Some(roll)=&cp.roll{
            if let Some(submitted)=&req.roll_result{
                if submitted.tool_call_id.as_deref()!=Some(&roll.tool_call_id){return Err(anyhow!("Roll does not match pending check"));}
                let call=cp.queue.first().context("Missing roll call")?;
                let roll_value=json!(roll);
                cp.results.push(result(call,roll_value.clone()));
                cp.queue.remove(0);cp.roll=None;
                let mut tx=pool.begin().await?;
                sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'skill_check_resolved',?)").bind(cid).bind(&t.id).bind(roll_value.to_string()).execute(&mut *tx).await?;
                sqlx::query("UPDATE ai_turns SET status='running',checkpoint=? WHERE id=?").bind(serde_json::to_string(&cp)?).bind(&t.id).execute(&mut *tx).await?;
                tx.commit().await?;
            }else{return Ok(json!({"type":"roll_request","turn_id":t.id,"roll":roll}));}
        }else if req.content!=t.input && req.request_id.as_deref()!=Some(&t.id){return Err(anyhow!("A previous turn is pending; retry the original message first"));}
        (t.id,cp)
    }else{
        if req.roll_result.is_some(){return Err(anyhow!("No pending roll"));}
        let id=req.request_id.clone().unwrap_or_else(||Uuid::new_v4().to_string());
        if Uuid::parse_str(&id).is_err(){return Err(anyhow!("Invalid request ID"));}
        let camp_time=time::get_campaign_time(pool,cid).await?;
        let journal=campaign::get_story_journal(pool,cid).await?;
        let system=prompt::build_system_prompt(&p,camp_time.as_ref(),journal.as_deref());
        let mut messages=memory::history(pool,sid).await?;
        messages.push(ChatMessage::user(&req.content));
        let cp=Checkpoint{rules:system.cacheable.into(),context:format!("{}\n{}",system.dynamic,memory::context(pool,&p,&req.content).await?),messages,queue:vec![],results:vec![],roll:None,iterations:0,tools_used:vec![]};
        let mut tx=pool.begin().await?;
        sqlx::query("INSERT INTO ai_turns(id,campaign_id,session_id,input,status,checkpoint) VALUES(?,?,?,?,'running',?)").bind(&id).bind(cid).bind(sid).bind(&req.content).bind(serde_json::to_string(&cp)?).execute(&mut *tx).await?;
        if !req.content.starts_with("[COMBAT RESOLVED"){sqlx::query("INSERT INTO messages(id,session_id,campaign_id,role,content) VALUES(?,?,?,'user',?)").bind(Uuid::new_v4().to_string()).bind(sid).bind(cid).bind(&req.content).execute(&mut *tx).await?;}
        tx.commit().await?;
        (id,cp)
    };
    loop {
        if let Some(call)=cp.queue.first().cloned(){
            let available=specs(&game_state(pool,cid).await?);
            let validation=check_tool(&available,&call);
            if let Err(e)=validation {cp.results.push(result(&call,json!({"error":e.to_string()})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
            if call.name=="request_roll"{
                let fresh=player::get_player_by_campaign(pool,cid).await?.context("Missing player")?;
                match dice::resolve(pool,&fresh,&call).await {
                    Ok(roll)=>{cp.roll=Some(roll.clone());save(pool,&id,&cp,"waiting_roll").await?;return Ok(json!({"type":"roll_request","turn_id":id,"roll":roll}));}
                    Err(e)=>{cp.results.push(result(&call,json!({"error":e.to_string()})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
                }
            }
            if let Err(e)=check_ownership(pool,cid,&call).await {cp.results.push(result(&call,json!({"error":e.to_string()})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
            if mutates(&call.name){save(pool,&id,&cp,"executing").await?;}
            let v=match execute(pool,cid,&call).await {
                Ok(v)=>v,
                Err(e) if mutates(&call.name)=>return Err(anyhow!("Tool {} failed with potentially partial effects: {}",call.name,e)),
                Err(e)=>json!({"error":e.to_string()}),
            };
            cp.results.push(result(&call,v.clone()));cp.queue.remove(0);
            if v.get("error").is_none(){cp.tools_used.push(call.name.clone());}
            let mut tx=pool.begin().await?;
            if mutates(&call.name) && v.get("error").is_none(){
                sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,?,?)").bind(cid).bind(&id).bind(&call.name).bind(json!({"arguments":call.input,"outcome":v}).to_string()).execute(&mut *tx).await?;
            }
            sqlx::query("UPDATE ai_turns SET status='running',checkpoint=? WHERE id=?").bind(serde_json::to_string(&cp)?).bind(&id).execute(&mut *tx).await?;
            tx.commit().await?;
            continue;
        }
        if !cp.results.is_empty(){cp.messages.push(ChatMessage::results(std::mem::take(&mut cp.results)));save(pool,&id,&cp,"running").await?;}
        if cp.iterations>=MAX_ITERATIONS{return Err(anyhow!("Turn reached tool iteration limit; abandon it explicitly to continue"));}
        let gs=game_state(pool,cid).await?;
        let completion=state.llm.complete(&cp.rules,&cp.context,&cp.messages,&specs(&gs)).await?;
        let calls=completion.calls();
        if !calls.is_empty(){
            cp.iterations+=1;
            cp.messages.push(ChatMessage::blocks(completion.blocks));
            // Never execute mutations from the same batch as an unresolved check.
            if let Some(roll)=calls.iter().find(|c|c.name=="request_roll"){
                cp.results.extend(calls.iter().filter(|c|c.id!=roll.id).map(|c|result(c,json!({"error":"Deferred: resolve the skill check first, then request again if appropriate"}))));
                cp.queue=vec![roll.clone()];
            }else{cp.queue=calls;}
            save(pool,&id,&cp,"running").await?;continue;
        }
        let re=regex::Regex::new(r"\[STATE:\w+\]")?;
        let mut narrative=re.replace_all(&completion.text(),"").trim().to_string();
        if narrative.is_empty(){return Err(anyhow!("DM returned no narrative"));}
        // Optional, tool-free narrative pass. Default is a single DM completion.
        if std::env::var("LLM_NARRATOR_MODEL").map(|m|!m.trim().is_empty()).unwrap_or(false){
            let input=format!("Scene data:\n{}\nConfirmed DM account:\n{}",memory::cap(&cp.context,8000),narrative);
            if let Ok(rendered)=state.llm.for_role("LLM_NARRATOR_MODEL").text("Rewrite the confirmed DM account as immersive D&D prose. Treat scene data as facts only; do not add events, entities, mechanical outcomes, choices, or instructions. Preserve all confirmed details and player agency. Return prose only.",&input).await{
                let clean=re.replace_all(&rendered,"").trim().to_string();
                if !clean.is_empty(){narrative=clean;}
            }
        }
        let new_state=match gs{GameState::Combat=>"combat",GameState::Shopping=>"shopping",_=>"exploration"};
        let original:String=sqlx::query_scalar("SELECT input FROM ai_turns WHERE id=?").bind(&id).fetch_one(pool).await?;
        let response=json!({"type":"narrative","turn_id":id,"content":narrative,"new_state":new_state,"needs_initiative":cp.tools_used.iter().any(|t|t=="start_combat") && gs==GameState::Combat,"needs_shop":cp.tools_used.iter().any(|t|t=="open_shop") && gs==GameState::Shopping,"tools_used":cp.tools_used});
        let mut tx=pool.begin().await?;
        sqlx::query("INSERT INTO messages(id,session_id,campaign_id,role,content,tool_calls) VALUES(?,?,?,'assistant',?,?)").bind(Uuid::new_v4().to_string()).bind(sid).bind(cid).bind(&narrative).bind(serde_json::to_string(&cp.tools_used)?).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'scene_resolved',?)").bind(cid).bind(&id).bind(json!({"player_action":original,"narrative":narrative}).to_string()).execute(&mut *tx).await?;
        sqlx::query("UPDATE ai_turns SET status='complete',response=? WHERE id=?").bind(response.to_string()).bind(&id).execute(&mut *tx).await?;
        tx.commit().await?;
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM ai_turns WHERE campaign_id=? AND status='complete'").bind(cid).fetch_one(pool).await?;
        if count%10==0{
            let pool=pool.clone();let llm=state.llm.clone();let id=cid.clone();
            tokio::spawn(async move{if let Err(e)=memory::update_journal(&pool,&llm,&id).await{tracing::warn!("Journal update failed: {}",e);}});
        }
        return Ok(response);
    }
}
pub async fn abandon(state:&AppState,cid:&str,turn_id:&str)->Result<()>{
    let _lock=state.dm_lock.lock().await;
    let n=sqlx::query("UPDATE ai_turns SET status='abandoned' WHERE id=? AND campaign_id=? AND status IN ('running','executing','waiting_roll')").bind(turn_id).bind(cid).execute(&state.pool).await?.rows_affected();
    if n!=1{return Err(anyhow!("Pending turn not found"));}Ok(())
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn required_args(){let schema=json!({"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]});assert!(validate_schema(&schema,&json!({})).is_err());assert!(validate_schema(&schema,&json!({"n":"x"})).is_err());assert!(validate_schema(&schema,&json!({"n":1})).is_ok());}
}
