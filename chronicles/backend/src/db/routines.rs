//! Recurring NPC routines tied to the authoritative campaign clock.
use anyhow::{ensure,Context,Result};
use serde::{Deserialize,Serialize};
use serde_json::{json,Value};
use sqlx::{SqliteConnection,SqlitePool};
use uuid::Uuid;
#[derive(Clone,Debug,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotInput{pub location_id:String,pub start_minute:i64,pub end_minute:i64,pub activity:String}
#[derive(Clone,Debug,Serialize,sqlx::FromRow)]
pub struct Slot{pub id:String,pub npc_id:String,pub location_id:String,pub start_minute:i64,pub end_minute:i64,pub activity:String}
fn covers(start:i64,end:i64,minute:i64)->bool{if start<end{minute>=start&&minute<end}else{minute>=start||minute<end}}
fn valid(slots:&[SlotInput])->Result<()>{
 ensure!(slots.len()<=12,"At most twelve daily routine intervals");
 let mut occupied=[false;1440];
 for s in slots{
   ensure!((0..1440).contains(&s.start_minute)&&(0..1440).contains(&s.end_minute)&&s.start_minute!=s.end_minute&&!s.activity.trim().is_empty()&&s.activity.chars().count()<=80,"Invalid schedule interval or activity");
   for (i,used) in occupied.iter_mut().enumerate(){if covers(s.start_minute,s.end_minute,i as i64){ensure!(!*used,"Overlapping daily NPC routines");*used=true;}}
 }Ok(())
}
pub async fn replace_on(conn:&mut SqliteConnection,cid:&str,npc:&str,slots:&[SlotInput])->Result<()>{
 valid(slots)?;
 let exists:i64=sqlx::query_scalar("SELECT COUNT(*) FROM npcs WHERE id=? AND campaign_id=? AND is_alive=1").bind(npc).bind(cid).fetch_one(&mut *conn).await?;
 ensure!(exists==1,"Unknown, dead or foreign NPC");
 for s in slots{let exists:i64=sqlx::query_scalar("SELECT COUNT(*) FROM locations WHERE id=? AND campaign_id=?").bind(&s.location_id).bind(cid).fetch_one(&mut *conn).await?;ensure!(exists==1,"Unknown or foreign schedule location");}
 sqlx::query("DELETE FROM npc_schedule_state WHERE campaign_id=? AND npc_id=?").bind(cid).bind(npc).execute(&mut *conn).await?;
 sqlx::query("DELETE FROM npc_schedule_slots WHERE campaign_id=? AND npc_id=?").bind(cid).bind(npc).execute(&mut *conn).await?;
 for s in slots{sqlx::query("INSERT INTO npc_schedule_slots(id,campaign_id,npc_id,location_id,start_minute,end_minute,activity) VALUES(?,?,?,?,?,?,?)").bind(Uuid::new_v4().to_string()).bind(cid).bind(npc).bind(&s.location_id).bind(s.start_minute).bind(s.end_minute).bind(s.activity.trim()).execute(&mut *conn).await?;}
 Ok(())
}
pub async fn list_on(conn:&mut SqliteConnection,cid:&str,npc:&str)->Result<Vec<Slot>>{
 Ok(sqlx::query_as("SELECT id,npc_id,location_id,start_minute,end_minute,activity FROM npc_schedule_slots WHERE campaign_id=? AND npc_id=? ORDER BY start_minute").bind(cid).bind(npc).fetch_all(&mut *conn).await?)
}
/// Resolve current interval directly rather than simulating every minute. Movement
/// is a location transition at the interval boundary, not a simulated journey.
pub async fn tick_on(conn:&mut SqliteConnection,cid:&str,source:&str,now:i64)->Result<Vec<Value>>{
 let in_combat:i64=sqlx::query_scalar("SELECT COUNT(*) FROM combat_encounters WHERE campaign_id=? AND status='active'").bind(cid).fetch_one(&mut *conn).await?;
 if in_combat>0{return Ok(vec![])}
 let slots:Vec<Slot>=sqlx::query_as("SELECT s.id,s.npc_id,s.location_id,s.start_minute,s.end_minute,s.activity FROM npc_schedule_slots s JOIN npcs n ON n.id=s.npc_id AND n.campaign_id=s.campaign_id WHERE s.campaign_id=? AND n.is_alive=1 ORDER BY s.npc_id,s.start_minute").bind(cid).fetch_all(&mut *conn).await?;
 let minute=(now%86400)/60;let midnight=now-now%86400;
 let mut events=vec![];let mut visited=std::collections::HashSet::new();
 for slot in &slots{if !visited.insert(&slot.npc_id){continue}
   let active=slots.iter().find(|s|s.npc_id==slot.npc_id&&covers(s.start_minute,s.end_minute,minute));
   let slot_id=active.map(|s|s.id.as_str());let activity=active.map(|s|s.activity.as_str()).unwrap_or("unscheduled");
   let occurrence=active.map(|s|midnight+s.start_minute*60-if s.start_minute>minute{86400}else{0}).unwrap_or(midnight);
   let old:Option<(Option<String>,i64)>=sqlx::query_as("SELECT slot_id,occurrence_seconds FROM npc_schedule_state WHERE npc_id=? AND campaign_id=?").bind(&slot.npc_id).bind(cid).fetch_optional(&mut *conn).await?;
   if old.as_ref().is_some_and(|(id,at)|id.as_deref()==slot_id&&(*at==occurrence||slot_id.is_none())){continue}
   if let Some(s)=active{sqlx::query("UPDATE npcs SET current_location_id=?,updated_at=datetime('now') WHERE id=? AND campaign_id=? AND is_alive=1").bind(&s.location_id).bind(&slot.npc_id).bind(cid).execute(&mut *conn).await?;}
   sqlx::query("INSERT INTO npc_schedule_state(npc_id,campaign_id,slot_id,activity,occurrence_seconds) VALUES(?,?,?,?,?) ON CONFLICT(npc_id) DO UPDATE SET slot_id=excluded.slot_id,activity=excluded.activity,occurrence_seconds=excluded.occurrence_seconds").bind(&slot.npc_id).bind(cid).bind(slot_id).bind(activity).bind(occurrence).execute(&mut *conn).await?;
   let event=json!({"npc_id":slot.npc_id,"activity":activity,"location_id":active.map(|s|&s.location_id),"at_game_seconds":now});
   sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'npc_routine_changed',?)").bind(cid).bind(source).bind(event.to_string()).execute(&mut *conn).await?;events.push(event);
 }Ok(events)
}
pub async fn observations(pool:&SqlitePool,cid:&str)->Result<Vec<Value>>{
 let rows:Vec<(String,String,String,Option<String>,String)>=sqlx::query_as("SELECT n.id,n.name,n.disposition,n.current_location_id,s.activity FROM npc_schedule_state s JOIN npcs n ON n.id=s.npc_id AND n.campaign_id=s.campaign_id WHERE s.campaign_id=? AND n.is_alive=1 ORDER BY CASE WHEN n.current_location_id IN (SELECT current_location_id FROM players WHERE campaign_id=?) THEN 0 ELSE 1 END,n.name LIMIT 30").bind(cid).bind(cid).fetch_all(pool).await?;
 Ok(rows.into_iter().map(|(id,name,disposition,location,activity)|json!({"npc_id":id,"name":name,"disposition":disposition,"location_id":location,"activity":activity})).collect())
}
/// Only merchants explicitly given a shop interval have opening hours.
pub async fn require_shop_open(conn:&mut SqliteConnection,cid:&str,npc:&str)->Result<()>{
 let slots=list_on(conn,cid,npc).await?;
 if !slots.iter().any(|s|s.activity.eq_ignore_ascii_case("shop")){return Ok(())}
 let now=super::time::get_campaign_time_on(conn,cid).await?.context("Missing clock")?.elapsed_seconds;
 let loc:Option<String>=sqlx::query_scalar("SELECT current_location_id FROM players WHERE campaign_id=? LIMIT 1").bind(cid).fetch_optional(&mut *conn).await?.flatten();
 let actual:Option<String>=sqlx::query_scalar("SELECT current_location_id FROM npcs WHERE campaign_id=? AND id=? AND is_alive=1").bind(cid).bind(npc).fetch_optional(&mut *conn).await?.flatten();
 ensure!(loc.is_some()&&actual==loc&&slots.iter().any(|s|s.activity.eq_ignore_ascii_case("shop")&&Some(s.location_id.as_str())==loc.as_deref()&&covers(s.start_minute,s.end_minute,(now%86400)/60)),"Merchant is closed or not at this location");
 Ok(())
}
#[cfg(test)]mod tests{use super::*;#[test]fn windows(){assert!(covers(1320,360,60));assert!(!covers(1320,360,360));assert!(covers(480,1020,480));let s=SlotInput{location_id:"a".into(),start_minute:1320,end_minute:360,activity:"sleep".into()};assert!(valid(&[s.clone()]).is_ok());assert!(valid(&[s,SlotInput{location_id:"b".into(),start_minute:0,end_minute:60,activity:"work".into()}]).is_err());}}
