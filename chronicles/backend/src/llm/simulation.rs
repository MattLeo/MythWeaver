//! Deterministic world progression. No model calls or player mutations occur here.
use anyhow::{bail,Context,Result};
use serde_json::{json,Value};
use sqlx::SqliteConnection;
use uuid::Uuid;
use super::ToolCall;

#[derive(sqlx::FromRow)]
struct Actor { id:String, name:String, goal:String, outcome:String, progress:i64, duration_days:i64, resources:i64, daily_cost:i64 }
fn step(progress:i64,resources:i64,cost:i64,duration:i64)->(i64,i64,bool){
    if resources<cost{return (progress,resources,false)}
    let progress=(progress+1).min(duration);
    (progress,resources-cost,progress==duration)
}
async fn event(conn:&mut SqliteConnection,cid:&str,turn:&str,kind:&str,payload:Value)->Result<()>{
    sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,?,?)").bind(cid).bind(turn).bind(kind).bind(payload.to_string()).execute(&mut *conn).await?;
    Ok(())
}
pub async fn tick(conn:&mut SqliteConnection,cid:&str,turn:&str)->Result<Vec<Value>>{
    let clock:Option<(i64,i64)>=sqlx::query_as("SELECT current_day,elapsed_seconds FROM campaign_time WHERE campaign_id=?").bind(cid).fetch_optional(&mut *conn).await?;
    let Some((day,now))=clock else{return Ok(vec![])};
    let last:Option<i64>=sqlx::query_scalar("SELECT last_day FROM world_clock WHERE campaign_id=?").bind(cid).fetch_optional(&mut *conn).await?;
    let start=last.unwrap_or(day);
    if day<start {bail!("Campaign clock moved backwards");}
    let mut outcomes=vec![];
    for current in (start+1)..=day {
        let actors=sqlx::query_as::<_,Actor>("SELECT id,name,goal,outcome,progress,duration_days,resources,daily_cost FROM world_actors WHERE campaign_id=? AND status='active' AND last_day<? AND (npc_id IS NULL OR EXISTS(SELECT 1 FROM npcs WHERE npcs.id=world_actors.npc_id AND is_alive=1)) ORDER BY id").bind(cid).bind(current).fetch_all(&mut *conn).await?;
        for a in actors{
            let (progress,resources,done)=step(a.progress,a.resources,a.daily_cost,a.duration_days);
            let status=if done{"completed"}else if progress==a.progress{"paused"}else{"active"};
            sqlx::query("UPDATE world_actors SET progress=?,resources=?,status=?,last_day=? WHERE id=? AND campaign_id=?").bind(progress).bind(resources).bind(status).bind(current).bind(&a.id).bind(cid).execute(&mut *conn).await?;
            if done{
                let payload=json!({"actor_id":a.id,"actor":a.name,"goal":a.goal,"outcome":a.outcome,"day":current});
                event(conn,cid,turn,"actor_goal_completed",payload.clone()).await?;
                sqlx::query("INSERT INTO world_facts(id,campaign_id,category,title,content) VALUES(?,?,'world_simulation',?,?)").bind(Uuid::new_v4().to_string()).bind(cid).bind(format!("{}: {}",a.name,a.goal)).bind(&a.outcome).execute(&mut *conn).await?;
                // Completion increases tensions with rivals, decreases tensions with allies.
                sqlx::query("UPDATE faction_relations SET tension=CASE WHEN tension>0 THEN MIN(100,tension+5) WHEN tension<0 THEN MAX(-100,tension-5) ELSE 0 END WHERE campaign_id=? AND (actor_a=? OR actor_b=?)").bind(cid).bind(&a.id).bind(&a.id).execute(&mut *conn).await?;
                outcomes.push(payload);
            }else if status=="paused"{
                let payload=json!({"actor_id":a.id,"actor":a.name,"goal":a.goal,"day":current,"reason":"insufficient resources"});
                event(conn,cid,turn,"actor_goal_paused",payload.clone()).await?;
                outcomes.push(payload);
            }
        }
    }
    // Canonize due off-screen developments exactly once, even if the DM never surfaces them.
    let due:Vec<(String,i64,i64,String)>=sqlx::query_as("SELECT id,due_day,COALESCE(due_seconds,(due_day-1)*86400),description FROM scheduled_developments WHERE campaign_id=? AND surfaced=0 AND COALESCE(due_seconds,(due_day-1)*86400)<=? ORDER BY COALESCE(due_seconds,(due_day-1)*86400),id").bind(cid).bind(now).fetch_all(&mut *conn).await?;
    for (id,due_day,due_seconds,description) in due{
        sqlx::query("UPDATE scheduled_developments SET surfaced=1 WHERE id=? AND campaign_id=? AND surfaced=0").bind(&id).bind(cid).execute(&mut *conn).await?;
        let payload=json!({"development_id":id,"day":due_day,"due_seconds":due_seconds,"outcome":description});
        event(conn,cid,turn,"scheduled_development_occurred",payload.clone()).await?;
        sqlx::query("INSERT INTO world_facts(id,campaign_id,category,title,content) VALUES(?,?,'world_simulation',?,?)").bind(Uuid::new_v4().to_string()).bind(cid).bind(format!("Development on day {}",due_day)).bind(&description).execute(&mut *conn).await?;
        outcomes.push(payload);
    }
    sqlx::query("INSERT INTO world_clock(campaign_id,last_day) VALUES(?,?) ON CONFLICT(campaign_id) DO UPDATE SET last_day=excluded.last_day").bind(cid).bind(day).execute(&mut *conn).await?;
    Ok(outcomes)
}
fn string<'a>(v:&'a Value,key:&str)->Result<&'a str>{
    let s=v[key].as_str().context("Missing string")?.trim();
    if s.is_empty()||s.chars().count()>1500{bail!("Invalid {}",key)}Ok(s)
}
fn number(v:&Value,key:&str,min:i64,max:i64)->Result<i64>{
    let n=v[key].as_i64().context("Missing integer")?;
    if !(min..=max).contains(&n){bail!("Invalid {}",key)}Ok(n)
}
pub async fn execute(conn:&mut SqliteConnection,cid:&str,call:&ToolCall)->Result<Value>{
    let a=&call.input;
    match call.name.as_str(){
        "define_world_actor"=>{
            let kind=string(a,"kind")?;
            let npc=a["npc_id"].as_str();
            let name=if kind=="npc"{
                let npc=npc.context("NPC actor needs persisted NPC ID")?;
                sqlx::query_scalar::<_,String>("SELECT name FROM npcs WHERE id=? AND campaign_id=? AND is_alive=1").bind(npc).bind(cid).fetch_optional(&mut *conn).await?.context("NPC not found")?
            }else if kind=="faction" && npc.is_none(){string(a,"name")?.to_owned()}else{bail!("Invalid actor kind")};
            let day:i64=sqlx::query_scalar("SELECT current_day FROM campaign_time WHERE campaign_id=?").bind(cid).fetch_one(&mut *conn).await?;
            let id=Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO world_actors(id,campaign_id,kind,name,npc_id,goal,outcome,duration_days,resources,daily_cost,last_day) VALUES(?,?,?,?,?,?,?,?,?,?,?)").bind(&id).bind(cid).bind(kind).bind(&name).bind(npc).bind(string(a,"goal")?).bind(string(a,"outcome")?).bind(number(a,"duration_days",1,90)?).bind(number(a,"resources",0,100)?).bind(number(a,"daily_cost",0,10)?).bind(day).execute(&mut *conn).await?;
            Ok(json!({"actor_id":id,"name":name,"status":"active"}))
        }
        "revise_world_goal"=>{
            let id=string(a,"actor_id")?;
            let day:i64=sqlx::query_scalar("SELECT current_day FROM campaign_time WHERE campaign_id=?").bind(cid).fetch_one(&mut *conn).await?;
            let n=sqlx::query("UPDATE world_actors SET goal=?,outcome=?,progress=0,duration_days=?,daily_cost=?,resources=?,status=?,last_day=? WHERE id=? AND campaign_id=?").bind(string(a,"goal")?).bind(string(a,"outcome")?).bind(number(a,"duration_days",1,90)?).bind(number(a,"daily_cost",0,10)?).bind(number(a,"resources",0,100)?).bind(string(a,"status")?).bind(day).bind(id).bind(cid).execute(&mut *conn).await?.rows_affected();
            if n!=1{bail!("Actor not found")}
            Ok(json!({"actor_id":id,"status":a["status"]}))
        }
        "set_faction_relation"=>{
            let mut ids=[string(a,"actor_a")?,string(a,"actor_b")?];ids.sort();
            if ids[0]==ids[1]{bail!("Faction cannot relate to itself")}
            let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM world_actors WHERE campaign_id=? AND kind='faction' AND id IN (?,?)").bind(cid).bind(ids[0]).bind(ids[1]).fetch_one(&mut *conn).await?;
            if count!=2{bail!("Faction not found")}
            let tension=number(a,"tension",-100,100)?;
            sqlx::query("INSERT INTO faction_relations(campaign_id,actor_a,actor_b,tension) VALUES(?,?,?,?) ON CONFLICT(campaign_id,actor_a,actor_b) DO UPDATE SET tension=excluded.tension").bind(cid).bind(ids[0]).bind(ids[1]).bind(tension).execute(&mut *conn).await?;
            Ok(json!({"actor_a":ids[0],"actor_b":ids[1],"tension":tension}))
        }
        "cancel_development"=>{
            let id=string(a,"id")?;
            let n=sqlx::query("DELETE FROM scheduled_developments WHERE id=? AND campaign_id=? AND surfaced=0").bind(id).bind(cid).execute(&mut *conn).await?.rows_affected();
            if n!=1{bail!("Development missing or already occurred")}
            Ok(json!({"cancelled":id}))
        }
        _=>bail!("Unknown simulation tool")
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn progresses_and_pauses(){assert_eq!(step(1,5,2,2),(2,3,true));assert_eq!(step(1,0,1,3),(1,0,false));}
}
