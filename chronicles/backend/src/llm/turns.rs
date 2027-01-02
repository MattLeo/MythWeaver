//! Durable DM orchestration. Each tool's effects and receipt commit together.
//! Legacy interrupted mutations remain fail-closed; new transactions can safely retry.
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;
use crate::{AppState,db::{campaign,player,time,combat,shop},models::{SendMessageRequest,GameState},tools};
use super::{ChatMessage,ToolCall,dice::{self,RollRequest},executor,memory,prompt,planner,simulation,embeddings,packet,chronicler,consequences};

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
    #[serde(default)] plan:Option<planner::TurnPlan>,
    #[serde(default)] planned_roll:bool,
    #[serde(default)] check_resolved:bool,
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
    if call.name=="advance_time"{time::activity_seconds(&call.input)?;}
    Ok(())
}
async fn check_ownership(pool:&mut sqlx::SqliteConnection,id:&str,call:&ToolCall)->Result<()> {
    for (key,table) in [("npc_id","npcs"),("location_id","locations"),("connected_to","locations"),("item_id","items"),("companion_id","companions"),("ability_id","abilities"),("merchant_npc_id","npcs"),("table_id","event_tables"),("event_entry_id","event_entries")] {
        if let Some(value)=call.input[key].as_str(){
            let exists: i64=sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {} WHERE id=? AND campaign_id=?",table)).bind(value).bind(id).fetch_one(&mut *pool).await?;
            if exists==0{return Err(anyhow!("Unknown or foreign {}",key));}
        }
    }
    Ok(())
}
async fn execute(pool:&mut sqlx::SqliteConnection,id:&str,call:&ToolCall)->Result<Value>{
    match call.name.as_str(){
        "update_thread"=>{
            let title=call.input["title"].as_str().context("title")?;
            let description=call.input["description"].as_str().context("description")?;
            let status=call.input["status"].as_str().context("status")?;
            let deadline=if let Some(day)=call.input["deadline_day"].as_i64(){
                let when=time::timestamp(day,call.input["deadline_minute"].as_i64().unwrap_or(0))?;
                let now=time::get_campaign_time_on(pool,id).await?.context("Missing clock")?.elapsed_seconds;
                if when<=now{return Err(anyhow!("Quest deadline must be in the future"))}Some(when)
            }else{None};
            sqlx::query("INSERT INTO narrative_threads(id,campaign_id,title,description,status,deadline_seconds) VALUES(?,?,?,?,?,?) ON CONFLICT(campaign_id,title) DO UPDATE SET description=excluded.description,status=excluded.status,deadline_seconds=COALESCE(excluded.deadline_seconds,narrative_threads.deadline_seconds)").bind(Uuid::new_v4().to_string()).bind(id).bind(title).bind(description).bind(status).bind(deadline).execute(&mut *pool).await?;
            Ok(json!({"title":title,"status":status}))
        }
        "schedule_development"=>{
            let now=time::get_campaign_time_on(pool,id).await?.context("Missing clock")?.elapsed_seconds;
            let due=call.input["due_day"].as_i64().context("due_day")?;
            let when=time::timestamp(due,call.input["minute_of_day"].as_i64().unwrap_or(0))?;
            if when<=now{return Err(anyhow!("Development must be scheduled in the future"));}
            let event_id=Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO scheduled_developments(id,campaign_id,due_day,description,due_seconds) VALUES(?,?,?,?,?)").bind(&event_id).bind(id).bind(due).bind(call.input["description"].as_str().context("description")?).bind(when).execute(&mut *pool).await?;
            Ok(json!({"id":event_id,"due_day":due,"due_seconds":when}))
        }
        "surface_development"=>{
            let event_id=call.input["id"].as_str().context("id")?;
            let done=sqlx::query("UPDATE scheduled_developments SET surfaced=1 WHERE id=? AND campaign_id=? AND surfaced=0 AND COALESCE(due_seconds,(due_day-1)*86400)<=(SELECT elapsed_seconds FROM campaign_time WHERE campaign_id=?)").bind(event_id).bind(id).bind(id).execute(&mut *pool).await?;
            if done.rows_affected()!=1{return Err(anyhow!("Development not due or already surfaced"));}
            Ok(json!({"surfaced":event_id}))
        }
        "define_world_actor"|"revise_world_goal"|"set_faction_relation"|"cancel_development"=>simulation::execute(pool,id,call).await,
        "apply_check_effect"=>{
            let p=player::get_player_by_campaign_on(pool,id).await?.context("Player missing")?;
            let a=&call.input;
            let label=a["label"].as_str().context("label required")?;
            let target=a["target"].as_str().context("target required")?;
            let kind=a["kind"].as_str().context("kind required")?;
            let value=a["value"].as_i64().unwrap_or(0);
            let uses=a["remaining_uses"].as_i64();
            let expires=a["expires_day"].as_i64();
            let day:Option<i64>=sqlx::query_scalar("SELECT current_day FROM campaign_time WHERE campaign_id=?").bind(id).fetch_optional(&mut *pool).await?;
            let day=day.unwrap_or(1);
            if label.trim().is_empty()||label.chars().count()>100||!(-10..=10).contains(&value)||uses.is_some_and(|v|!(1..=10).contains(&v))||expires.is_some_and(|v|v<day||v>day+30)||uses.is_none()&&expires.is_none(){return Err(anyhow!("Check effect requires a bounded expiration or uses"));}
            if !matches!(target,"all"|"skill"|"ability"|"saving_throw"|"str"|"dex"|"con"|"int"|"wis"|"cha")&&!dice::valid_skill(target){return Err(anyhow!("Invalid check effect target"));}
            let effect_id=Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO check_effects(id,campaign_id,player_id,label,target,kind,value,expires_day,remaining_uses) VALUES(?,?,?,?,?,?,?,?,?)").bind(&effect_id).bind(id).bind(&p.id).bind(label).bind(target).bind(kind).bind(value).bind(expires).bind(uses).execute(&mut *pool).await?;
            Ok(json!({"effect_id":effect_id,"label":label}))
        }
        "grant_item"=>{
            let created=executor::execute_tool(pool,id,"create_item",&call.input).await?;
            let item_id=created["item"]["id"].as_str().context("Created item missing ID")?;
            let granted=executor::execute_tool(pool,id,"give_item",&json!({"item_id":item_id})).await?;
            if granted.get("error").is_some(){return Err(anyhow!("Item grant failed"));}
            Ok(json!({"item":created["item"],"granted":true}))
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
        if req.roll_result.is_none() && t.input!=req.content{return Err(anyhow!("Request ID reused with different input"));}
        if t.status=="abandoned" {return Err(anyhow!("Turn was abandoned; start a new request"));}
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
                let roll_value=json!(roll);
                if cp.planned_roll {
                    cp.context.push_str(&format!("\nENGINE CONFIRMED CHECK (authoritative data): {}",roll_value));
                    cp.planned_roll=false;
                }else{
                    let call=cp.queue.first().context("Missing roll call")?;
                    cp.results.push(result(call,roll_value.clone()));
                    cp.queue.remove(0);
                }
                cp.check_resolved=true;cp.roll=None;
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
        // Initialize/synchronize the simulation clock before constructing current scene context.
        let mut world_tx=pool.begin().await?;
        time::tick_on(&mut *world_tx,cid,&id).await?;
        world_tx.commit().await?;
        let camp_time=time::get_campaign_time(pool,cid).await?;
        let journal=campaign::get_story_journal(pool,cid).await?;
        let system=prompt::build_system_prompt(&p,camp_time.as_ref(),journal.as_deref());
        let mut messages=memory::history(pool,sid).await?;
        messages.push(ChatMessage::user(&req.content));
        let cp=Checkpoint{rules:system.cacheable.into(),context:format!("{}\n{}\n{}",system.dynamic,packet::build(pool,&p,&req.content).await?,memory::context(pool,&p,&req.content).await?),messages,queue:vec![],results:vec![],roll:None,iterations:0,tools_used:vec![],plan:None,planned_roll:false,check_resolved:false};
        let mut tx=pool.begin().await?;
        sqlx::query("INSERT INTO ai_turns(id,campaign_id,session_id,input,status,checkpoint) VALUES(?,?,?,?,'running',?)").bind(&id).bind(cid).bind(sid).bind(&req.content).bind(serde_json::to_string(&cp)?).execute(&mut *tx).await?;
        if !req.content.starts_with("[COMBAT RESOLVED"){sqlx::query("INSERT INTO messages(id,session_id,campaign_id,role,content) VALUES(?,?,?,'user',?)").bind(Uuid::new_v4().to_string()).bind(sid).bind(cid).bind(&req.content).execute(&mut *tx).await?;}
        tx.commit().await?;
        (id,cp)
    };
    // Planning is read-only, persisted once; older checkpoints remain resumable.
    if cp.plan.is_none() && cp.iterations==0 && cp.queue.is_empty() && !cp.check_resolved && std::env::var("LLM_PLANNER_ENABLED").ok().as_deref()!=Some("false"){
        let original:String=sqlx::query_scalar("SELECT input FROM ai_turns WHERE id=?").bind(&id).fetch_one(pool).await?;
        let plan=match planner::plan(&state.llm,&cp.context,&original,&cp.messages).await{
            Ok(plan)=>plan,
            Err(err)=>{tracing::warn!("Director plan unavailable; using direct tool loop: {}",err);planner::TurnPlan{intent:planner::Intent::Other,situation:"Planning unavailable; interpret the original player action using DM rules.".into(),action:planner::Action::Narrate}}
        };
        cp.context.push_str(&format!("\nDIRECTOR PLAN (advisory data): {}",serde_json::to_string(&plan)?));
        cp.plan=Some(plan);
        save(pool,&id,&cp,"running").await?;
    }
    if let Some(check)=cp.plan.as_ref().and_then(|p|p.check(&id)).filter(|_|!cp.check_resolved&&cp.iterations==0&&cp.roll.is_none()){
        if game_state(pool,cid).await?==GameState::Exploration {
            let mut tx=pool.begin().await?;
            let fresh=player::get_player_by_campaign_on(&mut *tx,cid).await?.context("Missing player")?;
            let roll=dice::resolve(&mut *tx,&fresh,&check).await?;
            cp.roll=Some(roll.clone());cp.planned_roll=true;
            sqlx::query("UPDATE ai_turns SET status='waiting_roll',checkpoint=? WHERE id=?").bind(serde_json::to_string(&cp)?).bind(&id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(json!({"type":"roll_request","turn_id":id,"roll":roll}));
        }
    }
    loop {
        if let Some(call)=cp.queue.first().cloned(){
            let available=specs(&game_state(pool,cid).await?);
            let validation=check_tool(&available,&call);
            if let Err(e)=validation {cp.results.push(result(&call,json!({"error":e.to_string()})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
            if call.name=="request_roll"{
                if cp.check_resolved{cp.results.push(result(&call,json!({"error":"This turn already resolved its check. Honor that outcome."})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
                let mut tx=pool.begin().await?;
                let fresh=player::get_player_by_campaign_on(&mut *tx,cid).await?.context("Missing player")?;
                match dice::resolve(&mut *tx,&fresh,&call).await {
                    Ok(roll)=>{
                        cp.roll=Some(roll.clone());
                        sqlx::query("UPDATE ai_turns SET status='waiting_roll',checkpoint=? WHERE id=?").bind(serde_json::to_string(&cp)?).bind(&id).execute(&mut *tx).await?;
                        tx.commit().await?;
                        return Ok(json!({"type":"roll_request","turn_id":id,"roll":roll}));
                    }
                    Err(e)=>{tx.rollback().await?;cp.results.push(result(&call,json!({"error":e.to_string()})));cp.queue.remove(0);save(pool,&id,&cp,"running").await?;continue;}
                }
            }
            // All tool statements, world ticks, event receipts and checkpoint share one transaction.
            let mut tx=pool.begin().await?;
            let action=async {
                let actual=if combat::get_active_encounter_on(&mut *tx,cid).await?.is_some(){GameState::Combat}else if shop::get_active_shop_on(&mut *tx,cid).await?.is_some(){GameState::Shopping}else{GameState::Exploration};
                check_tool(&specs(&actual),&call)?;
                check_ownership(&mut *tx,cid,&call).await?;
                if call.name=="advance_time" && (
                    cp.tools_used.iter().any(|t|t=="advance_time") ||
                    call.input.get("steps").is_some() && cp.tools_used.iter().any(|t|t=="move_player"||t=="rest")
                ){return Err(anyhow!("Elapsed time already accounted for; do not duplicate travel, rest or an explicit time charge"));}
                let mut v=execute(&mut *tx,cid,&call).await?;
                if v.get("error").is_some(){return Err(anyhow!("{}",v["error"]));}
                if matches!(call.name.as_str(),"advance_time"|"rest"|"move_player"|"set_npc_schedule"){
                    let developments=time::tick_on(&mut *tx,cid,&id).await?;
                    if !developments.is_empty(){v["world_developments"]=json!(developments);}
                }
                Ok::<Value,anyhow::Error>(v)
            }.await;
            match action{
                Ok(v)=>{
                    cp.results.push(result(&call,v.clone()));cp.queue.remove(0);cp.tools_used.push(call.name.clone());
                    if mutates(&call.name){
                        sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,?,?)").bind(cid).bind(&id).bind(&call.name).bind(json!({"arguments":call.input,"outcome":v}).to_string()).execute(&mut *tx).await?;
                    }
                    sqlx::query("UPDATE ai_turns SET status='running',checkpoint=? WHERE id=?").bind(serde_json::to_string(&cp)?).bind(&id).execute(&mut *tx).await?;
                    tx.commit().await?;
                }
                Err(err)=>{
                    tx.rollback().await?;
                    cp.results.push(result(&call,json!({"error":err.to_string()})));cp.queue.remove(0);
                    save(pool,&id,&cp,"running").await?;
                }
            }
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
        let mut response=json!({"type":"narrative","turn_id":id,"content":narrative,"new_state":new_state,"needs_initiative":cp.tools_used.iter().any(|t|t=="start_combat") && gs==GameState::Combat,"needs_shop":cp.tools_used.iter().any(|t|t=="open_shop") && gs==GameState::Shopping,"tools_used":cp.tools_used});
        let mut tx=pool.begin().await?;
        // A normal completed exploration turn cannot freeze time simply because
        // the model forgot a clock tool. Charge only once, atomically with its response.
        if gs==GameState::Exploration && !original.starts_with("[COMBAT RESOLVED") && !original.starts_with("[SHOP CLOSED")
            && !cp.tools_used.iter().any(|t|matches!(t.as_str(),"advance_time"|"rest"|"move_player"|"open_shop"|"start_combat")) {
            let seconds=match cp.plan.as_ref().map(|p|&p.intent){
                Some(planner::Intent::Dialogue)=>120,
                Some(planner::Intent::Investigation)=>600,
                Some(planner::Intent::Interaction)=>300,
                Some(planner::Intent::Travel|planner::Intent::Combat|planner::Intent::Rest|planner::Intent::Shopping)=>0,
                _=>60,
            };
            if seconds>0{
                let (clock,events)=time::advance_and_tick_on(&mut *tx,cid,&id,seconds,"completed scene activity").await?;
                response["time"]=json!(clock);
                response["world_developments"]=json!(events);
            }
        }
        if response.get("time").is_none(){response["time"]=json!(time::get_campaign_time_on(&mut *tx,cid).await?);}
        sqlx::query("INSERT INTO messages(id,session_id,campaign_id,role,content,tool_calls) VALUES(?,?,?,'assistant',?,?)").bind(Uuid::new_v4().to_string()).bind(sid).bind(cid).bind(&narrative).bind(serde_json::to_string(&cp.tools_used)?).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'scene_resolved',?)").bind(cid).bind(&id).bind(json!({"player_action":original,"narrative":narrative}).to_string()).execute(&mut *tx).await?;
        sqlx::query("UPDATE ai_turns SET status='complete',response=? WHERE id=?").bind(response.to_string()).bind(&id).execute(&mut *tx).await?;
        chronicler::enqueue(&mut *tx,cid,&id).await?;
        tx.commit().await?;
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM ai_turns WHERE campaign_id=? AND status='complete'").bind(cid).fetch_one(pool).await?;
        if let Some(embedding)=embeddings::Embeddings::configured(){
            let pool=pool.clone();let cid=cid.clone();
            tokio::spawn(async move{if let Err(err)=embedding.index(&pool,&cid).await{tracing::warn!("Embedding indexing failed: {}",err);}});
        }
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

#[cfg(test)]
mod integration_tests{
    use super::*;
    async fn db()->SqlitePool{
        let pool=sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        for sql in [include_str!("../../migrations/001_initial_schema.sql"),include_str!("../../migrations/005_ai_turns.sql"),include_str!("../../migrations/006_ai_simulation.sql"),include_str!("../../migrations/007_story_framework.sql"),include_str!("../../migrations/008_precise_clock.sql"),include_str!("../../migrations/009_tactics_and_routines.sql")]{
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO campaigns(id,name) VALUES('c','Campaign'); INSERT INTO campaign_time(id,campaign_id,current_day) VALUES('t','c',1); INSERT INTO players(id,campaign_id,name,race,class,background,cha,level) VALUES('p','c','Hero','Human','Bard','Sage',14,2);").execute(&pool).await.unwrap();
        pool
    }
    #[tokio::test]
    async fn failed_shop_rolls_back_partial_inserts(){
        let pool=db().await;let mut tx=pool.begin().await.unwrap();
        let call=ToolCall{id:"test".into(),name:"open_shop".into(),input:json!({"shop_name":"Merchant","shop_type":"general","items":[{"name":"Good","item_type":"wondrous"},{"name":"Bad","item_type":"invalid"}]})};
        assert!(execute(&mut *tx,"c",&call).await.is_err());
        tx.rollback().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM shop_sessions").fetch_one(&pool).await.unwrap();
        let items:i64=sqlx::query_scalar("SELECT COUNT(*) FROM shop_items").fetch_one(&pool).await.unwrap();
        assert_eq!((count,items),(0,0));
    }
    #[tokio::test]
    async fn world_progresses_exactly_once(){
        let pool=db().await;let mut tx=pool.begin().await.unwrap();
        simulation::tick(&mut *tx,"c","turn").await.unwrap();
        let actor=ToolCall{id:"a".into(),name:"define_world_actor".into(),input:json!({"kind":"faction","name":"Guild","goal":"Build a market","outcome":"A market opens","duration_days":2,"resources":5,"daily_cost":1})};
        simulation::execute(&mut *tx,"c",&actor).await.unwrap();
        sqlx::query("INSERT INTO scheduled_developments(id,campaign_id,due_day,description) VALUES('due','c',2,'Festival begins')").execute(&mut *tx).await.unwrap();
        sqlx::query("UPDATE campaign_time SET current_day=3,elapsed_seconds=201600 WHERE campaign_id='c'").execute(&mut *tx).await.unwrap();
        assert_eq!(simulation::tick(&mut *tx,"c","turn").await.unwrap().len(),2);
        assert!(simulation::tick(&mut *tx,"c","turn").await.unwrap().is_empty());
        tx.commit().await.unwrap();
        let state:(i64,i64,String)=sqlx::query_as("SELECT progress,resources,status FROM world_actors").fetch_one(&pool).await.unwrap();
        assert_eq!(state,(2,3,"completed".into()));
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM campaign_events").fetch_one(&pool).await.unwrap();
        assert_eq!(count,2);
    }
    #[tokio::test]
    async fn consequence_applies_once_and_changes_shop_seed() {
        let pool=db().await;
        sqlx::query("INSERT INTO locations(id,campaign_id,name,description) VALUES('loc','c','Town','Town'); UPDATE players SET current_location_id='loc' WHERE id='p'; INSERT INTO sessions(id,campaign_id) VALUES('s','c'); INSERT INTO ai_turns(id,campaign_id,session_id,input,status,checkpoint,response) VALUES('turn','c','s','action','complete','{}','{}');").execute(&pool).await.unwrap();
        let mut tx=pool.begin().await.unwrap();
        chronicler::enqueue(&mut *tx,"c","turn").await.unwrap();
        chronicler::enqueue(&mut *tx,"c","turn").await.unwrap();
        let jobs:i64=sqlx::query_scalar("SELECT COUNT(*) FROM chronicle_jobs").fetch_one(&mut *tx).await.unwrap();
        assert_eq!(jobs,1);
        let when=consequences::now(&mut *tx,"c").await.unwrap();
        let proposal=consequences::Proposal{kind:"price_change".into(),description:"Supplies disrupted".into(),evidence:"The town's supplies were disrupted.".into(),npc_id:None,disposition:None,amount:90,delay_days:0,duration_days:2};
        assert!(consequences::propose(&mut *tx,"c","turn",Some("loc"),when,&proposal).await.unwrap());
        assert!(!consequences::propose(&mut *tx,"c","turn",Some("loc"),when,&proposal).await.unwrap());
        consequences::tick(&mut *tx,"c","turn").await.unwrap();
        consequences::tick(&mut *tx,"c","turn").await.unwrap();
        let events:i64=sqlx::query_scalar("SELECT COUNT(*) FROM campaign_events WHERE event_type='consequence_changed'").fetch_one(&mut *tx).await.unwrap();
        assert_eq!(events,1);
        let opened=shop::open_shop_on(&mut *tx,"c","Merchant","general",None,vec![json!({"name":"Rope","item_type":"wondrous","price_gp":10,"quantity":4})]).await.unwrap();
        assert_eq!(opened["price_change_percent"],50);
        let price:(i64,i64)=sqlx::query_as("SELECT price_pp,price_gp FROM shop_items").fetch_one(&mut *tx).await.unwrap();
        assert_eq!(price,(1,5));
        tx.commit().await.unwrap();
        sqlx::query("UPDATE campaign_time SET current_day=4,elapsed_seconds=288000 WHERE campaign_id='c'").execute(&pool).await.unwrap();
        let mut tx=pool.begin().await.unwrap();
        consequences::tick(&mut *tx,"c","turn").await.unwrap();
        assert_eq!(consequences::market(&mut *tx,"c").await.unwrap(),(0,0));
        tx.commit().await.unwrap();
    }
    #[tokio::test]
    async fn precise_clock_schedules_same_day_events_and_deadlines(){
        let pool=db().await;
        let mut tx=pool.begin().await.unwrap();
        let before=time::get_campaign_time_on(&mut *tx,"c").await.unwrap().unwrap();
        assert_eq!(before.elapsed_seconds,28800);
        let due=before.elapsed_seconds+600;
        sqlx::query("INSERT INTO scheduled_developments(id,campaign_id,due_day,description,due_seconds) VALUES('same','c',1,'Meeting starts',?)").bind(due).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO narrative_threads(id,campaign_id,title,description,status,deadline_seconds) VALUES('quest','c','Deliver letter','Before meeting','open',?)").bind(due).execute(&mut *tx).await.unwrap();
        let (clock,events)=time::advance_and_tick_on(&mut *tx,"c","first",599,"wait").await.unwrap();
        assert_eq!(clock.elapsed_seconds,29399);
        assert!(events.is_empty());
        let (clock,events)=time::advance_and_tick_on(&mut *tx,"c","second",1,"wait").await.unwrap();
        assert_eq!(clock.elapsed_seconds,due);
        assert_eq!(events.len(),2);
        assert!(time::tick_on(&mut *tx,"c","retry").await.unwrap().is_empty());
        let status:String=sqlx::query_scalar("SELECT status FROM narrative_threads WHERE id='quest'").fetch_one(&mut *tx).await.unwrap();
        assert_eq!(status,"failed");
        tx.rollback().await.unwrap();
        let restored=time::get_campaign_time(&pool,"c").await.unwrap().unwrap();
        assert_eq!(restored.elapsed_seconds,28800);
    }
    #[tokio::test]
    async fn travel_rest_and_shop_use_precise_durations(){
        let pool=db().await;
        sqlx::query("INSERT INTO locations(id,campaign_id,name,description) VALUES('a','c','A','A'),('b','c','B','B'); UPDATE players SET current_location_id='a' WHERE id='p';").execute(&pool).await.unwrap();
        let mut tx=pool.begin().await.unwrap();
        time::set_route_on(&mut *tx,"c","a","b",4800,"difficult").await.unwrap();
        let call=ToolCall{id:"walk".into(),name:"move_player".into(),input:json!({"location_id":"b"})};
        let v=execute(&mut *tx,"c",&call).await.unwrap();
        assert_eq!(v["elapsed_seconds"],7200);
        let v=execute(&mut *tx,"c",&call).await.unwrap();
        assert_eq!(v["elapsed_seconds"],0);
        let rest=ToolCall{id:"rest".into(),name:"rest".into(),input:json!({"rest_type":"long"})};
        let v=execute(&mut *tx,"c",&rest).await.unwrap();
        assert_eq!(v["elapsed_seconds"],28800);
        assert_eq!(v["time"]["elapsed_seconds"],64800);
        let short=ToolCall{id:"short".into(),name:"rest".into(),input:json!({"rest_type":"short"})};
        let v=execute(&mut *tx,"c",&short).await.unwrap();
        assert_eq!(v["elapsed_seconds"],3600);
        shop::open_shop_on(&mut *tx,"c","Merchant","general",None,vec![]).await.unwrap();
        tx.commit().await.unwrap();
        let closed=shop::close_shop(&pool,"c").await.unwrap();
        assert_eq!(closed["time"]["elapsed_seconds"],69000);
        let _=shop::close_shop(&pool,"c").await.unwrap();
        assert_eq!(time::get_campaign_time(&pool,"c").await.unwrap().unwrap().elapsed_seconds,69000);
    }
    #[tokio::test]
    async fn migration_keeps_legacy_day_and_consequence_timing(){
        let pool=sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        for sql in [include_str!("../../migrations/001_initial_schema.sql"),include_str!("../../migrations/005_ai_turns.sql"),include_str!("../../migrations/006_ai_simulation.sql"),include_str!("../../migrations/007_story_framework.sql")]{
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO campaigns(id,name) VALUES('c','Legacy'); INSERT INTO campaign_time(id,campaign_id,current_day,time_of_day) VALUES('t','c',2,'evening'); INSERT INTO sessions(id,campaign_id) VALUES('s','c'); INSERT INTO ai_turns(id,campaign_id,session_id,input,status,checkpoint,response) VALUES('turn','c','s','act','complete','{}','{}'); INSERT INTO story_consequences(id,campaign_id,turn_id,kind,description,evidence,due_step,end_step) VALUES('effect','c','turn','story','event','quote',13,21); INSERT INTO chronicle_jobs(turn_id,campaign_id,game_step) VALUES('turn','c',13);").execute(&pool).await.unwrap();
        sqlx::query(include_str!("../../migrations/008_precise_clock.sql")).execute(&pool).await.unwrap();
        let t=time::get_campaign_time(&pool,"c").await.unwrap().unwrap();
        assert_eq!((t.current_day,t.elapsed_seconds),(2,158400));
        let dates:(i64,i64)=sqlx::query_as("SELECT due_seconds,end_seconds FROM story_consequences").fetch_one(&pool).await.unwrap();
        assert_eq!(dates,(158400,244800));
        let job:i64=sqlx::query_scalar("SELECT game_seconds FROM chronicle_jobs").fetch_one(&pool).await.unwrap();
        assert_eq!(job,158400);
    }
    #[tokio::test]
    async fn tactical_encounter_persists_positions_and_enforces_movement(){
        let pool=db().await;
        let p=player::get_player_by_campaign(&pool,"c").await.unwrap().unwrap();
        let result=combat::start_combat(&pool,"c",&p,vec![json!({"enemy_name":"Guard","enemy_hp":10,"enemy_ac":10})],vec![]).await.unwrap();
        let enc=result["encounter_id"].as_str().unwrap();
        let b=crate::db::tactical::load(&pool,enc).await.unwrap().unwrap();
        let me=b.tokens.iter().find(|t|t.actor_id==p.id).unwrap();
        let target=b.tokens.iter().find(|t|t.side=="enemy").unwrap();
        assert_eq!(me.movement_left,30);
        assert!(crate::db::tactical::validate_target(&pool,enc,&p.id,&target.actor_id,5).await.is_err());
        sqlx::query("UPDATE combat_enemies SET initiative_score=1 WHERE encounter_id=?").bind(enc).execute(&pool).await.unwrap();
        combat::submit_player_initiative(&pool,"c",&p,20,None).await.unwrap();
        let move_result=crate::db::tactical::move_player(&pool,"c",&p,crate::db::tactical::Point{x:me.x+2,y:me.y}).await.unwrap();
        assert_eq!(move_result["spent_feet"],10);
        assert_eq!(move_result["movement_left"],20);
        assert!(crate::db::tactical::move_player(&pool,"c",&p,crate::db::tactical::Point{x:target.x,y:target.y}).await.is_err());
        assert!(combat::resolve_player_attack(&pool,"c",&p,20,&target.actor_id).await.is_err());
        let after=crate::db::tactical::load(&pool,enc).await.unwrap().unwrap();
        assert_eq!(after.tokens.iter().find(|t|t.actor_id==p.id).unwrap().x,me.x+2);
        let (reachable,_)=crate::db::tactical::approach(&pool,enc,&target.actor_id,&p.id,None).await.unwrap();
        assert!(reachable);
        assert!(crate::db::tactical::validate_target(&pool,enc,&p.id,&target.actor_id,5).await.is_ok());
    }
    #[tokio::test]
    async fn npc_routine_moves_once_and_closes_merchant(){
        let pool=db().await;
        sqlx::query("INSERT INTO locations(id,campaign_id,name,description) VALUES('home','c','Home','Home'),('shop','c','Shop','Shop'); UPDATE players SET current_location_id='shop' WHERE id='p'; INSERT INTO npcs(id,campaign_id,name,description,current_location_id) VALUES('m','c','Merchant','Merchant','home');").execute(&pool).await.unwrap();
        let mut tx=pool.begin().await.unwrap();
        let slots=vec![crate::db::routines::SlotInput{location_id:"shop".into(),start_minute:480,end_minute:1020,activity:"shop".into()},crate::db::routines::SlotInput{location_id:"home".into(),start_minute:1320,end_minute:360,activity:"sleep".into()}];
        crate::db::routines::replace_on(&mut *tx,"c","m",&slots).await.unwrap();
        assert_eq!(time::tick_on(&mut *tx,"c","start").await.unwrap().len(),1);
        assert!(time::tick_on(&mut *tx,"c","retry").await.unwrap().is_empty());
        crate::db::routines::require_shop_open(&mut *tx,"c","m").await.unwrap();
        time::advance_and_tick_on(&mut *tx,"c","night",16*3600,"waiting").await.unwrap();
        let loc:String=sqlx::query_scalar("SELECT current_location_id FROM npcs WHERE id='m'").fetch_one(&mut *tx).await.unwrap();
        assert_eq!(loc,"home");
        assert!(crate::db::routines::require_shop_open(&mut *tx,"c","m").await.is_err());
        tx.commit().await.unwrap();
    }
    #[tokio::test]
    async fn persisted_effect_consumed_only_on_commit(){
        let pool=db().await;
        sqlx::query("INSERT INTO check_effects(id,campaign_id,player_id,label,target,kind,value,remaining_uses) VALUES('e','c','p','Help','persuasion','advantage',0,1)").execute(&pool).await.unwrap();
        let call=ToolCall{id:"check".into(),name:"request_roll".into(),input:json!({"die":"d20","skill":"persuasion","dc":12,"reason":"Ask for help"})};
        let mut tx=pool.begin().await.unwrap();
        let p=player::get_player_by_campaign_on(&mut *tx,"c").await.unwrap().unwrap();
        let roll=dice::resolve(&mut *tx,&p,&call).await.unwrap();
        assert_eq!(roll.mode,"advantage");assert_eq!(roll.raw_rolls.len(),2);assert_eq!(roll.modifier,3);
        tx.rollback().await.unwrap();
        let uses:i64=sqlx::query_scalar("SELECT remaining_uses FROM check_effects WHERE id='e'").fetch_one(&pool).await.unwrap();
        assert_eq!(uses,1);
        let mut tx=pool.begin().await.unwrap();
        dice::resolve(&mut *tx,&p,&call).await.unwrap();tx.commit().await.unwrap();
        let uses:i64=sqlx::query_scalar("SELECT remaining_uses FROM check_effects WHERE id='e'").fetch_one(&pool).await.unwrap();assert_eq!(uses,0);
    }
}
