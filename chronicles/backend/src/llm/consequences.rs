//! Model proposals are not effects. This module owns timing, limits and application.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqliteConnection;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub kind: String,
    pub description: String,
    pub evidence: String,
    #[serde(default)] pub npc_id: Option<String>,
    #[serde(default)] pub disposition: Option<String>,
    #[serde(default)] pub amount: i64,
    #[serde(default)] pub delay_days: i64,
    #[serde(default)] pub duration_days: i64,
}
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Consequence {
    pub id: String, pub kind: String, pub location_id: Option<String>, pub npc_id: Option<String>,
    pub description: String, pub amount: i64, pub disposition: Option<String>,
    pub due_step: i64, pub end_step: i64, pub stage: i64, pub status: String,
}
pub async fn now(conn: &mut SqliteConnection, cid: &str) -> Result<i64> {
    let t: Option<(i64,String)> = sqlx::query_as("SELECT current_day,time_of_day FROM campaign_time WHERE campaign_id=?")
        .bind(cid).fetch_optional(&mut *conn).await?;
    Ok(t.map(|(day,period)| day.saturating_sub(1).saturating_mul(8).saturating_add(
        ["dawn","morning","midday","afternoon","dusk","evening","night","deep_night"]
        .iter().position(|p| *p==period.as_str()).unwrap_or(1) as i64)).unwrap_or(0))
}
pub async fn propose(conn: &mut SqliteConnection, cid: &str, turn: &str, location: Option<&str>, step: i64, p: &Proposal) -> Result<bool> {
    if p.description.trim().is_empty() || p.description.chars().count()>500 { return Ok(false); }
    let mut amount=0; let mut npc=None; let mut disposition=None;
    match p.kind.as_str() {
        "story" => {},
        "price_change" if location.is_some() => { amount=p.amount.clamp(-50,50); if amount==0{return Ok(false);} },
        "shortage" if location.is_some() => { amount=p.amount.clamp(0,75); if amount==0{return Ok(false);} },
        "investigation" if location.is_some() => {},
        "disposition_change" => {
            let Some(id)=p.npc_id.as_deref() else{return Ok(false)};
            let Some(d)=p.disposition.as_deref().filter(|d| ["hostile","unfriendly","neutral","friendly","allied"].contains(d)) else{return Ok(false)};
            let exists:i64=sqlx::query_scalar("SELECT COUNT(*) FROM npcs WHERE id=? AND campaign_id=? AND is_alive=1 AND current_location_id IS ?")
                .bind(id).bind(cid).bind(location).fetch_one(&mut *conn).await?;
            if exists!=1 || location.is_none(){return Ok(false)}
            npc=Some(id);disposition=Some(d);
        },
        _=>return Ok(false),
    }
    let due=step.saturating_add(p.delay_days.clamp(0,14)*8);
    let end=due.saturating_add(p.duration_days.clamp(1,30).max(if p.kind=="investigation"{3}else{1})*8);
    let changed=sqlx::query("INSERT OR IGNORE INTO story_consequences(id,campaign_id,turn_id,location_id,npc_id,kind,description,evidence,amount,disposition,due_step,end_step) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(cid).bind(turn).bind(location).bind(npc).bind(&p.kind)
        .bind(&p.description).bind(&p.evidence).bind(amount).bind(disposition).bind(due).bind(end)
        .execute(&mut *conn).await?.rows_affected();
    Ok(changed==1)
}
pub async fn tick(conn: &mut SqliteConnection, cid: &str, turn: &str) -> Result<()> {
    let now=now(conn,cid).await?;
    let rows=sqlx::query_as::<_,Consequence>("SELECT id,kind,location_id,npc_id,description,amount,disposition,due_step,end_step,stage,status FROM story_consequences WHERE campaign_id=? AND status!='ended' AND due_step<=? ORDER BY due_step,id")
        .bind(cid).bind(now).fetch_all(&mut *conn).await?;
    for c in rows {
        let stage=if c.kind=="investigation"{(1+(now-c.due_step)/8).min(3)}else{0};
        let status=if c.kind=="disposition_change" {
            sqlx::query("UPDATE npcs SET disposition=?,updated_at=datetime('now') WHERE id=? AND campaign_id=? AND is_alive=1")
                .bind(&c.disposition).bind(&c.npc_id).bind(cid).execute(&mut *conn).await?;
            "ended"
        }else if now>=c.end_step && c.status=="active" && (c.kind!="investigation" || c.stage==3) {"ended"}else{"active"};
        if status!=c.status || stage!=c.stage {
            sqlx::query("UPDATE story_consequences SET status=?,stage=? WHERE id=? AND campaign_id=?").bind(status).bind(stage).bind(&c.id).bind(cid).execute(&mut *conn).await?;
            sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'consequence_changed',?)")
                .bind(cid).bind(turn).bind(json!({"id":c.id,"kind":c.kind,"status":status,"stage":stage,"description":c.description}).to_string()).execute(&mut *conn).await?;
        }
    }
    Ok(())
}
pub async fn market(conn:&mut SqliteConnection,cid:&str)->Result<(i64,i64)> {
    let result:(i64,i64)=sqlx::query_as("SELECT COALESCE(SUM(CASE WHEN kind='price_change' THEN amount ELSE 0 END),0),COALESCE(MAX(CASE WHEN kind='shortage' THEN amount ELSE 0 END),0) FROM story_consequences WHERE campaign_id=? AND status='active' AND location_id=(SELECT current_location_id FROM players WHERE campaign_id=? LIMIT 1)")
        .bind(cid).bind(cid).fetch_one(&mut *conn).await?;
    Ok((result.0.clamp(-50,50),result.1.clamp(0,75)))
}
pub fn adjusted_price(pp:i64,gp:i64,sp:i64,cp:i64,percent:i64)->(i64,i64,i64,i64){
    let total=pp.max(0).saturating_mul(1000).saturating_add(gp.max(0).saturating_mul(100)).saturating_add(sp.max(0).saturating_mul(10)).saturating_add(cp.max(0));
    let cost=total.saturating_mul(100+percent.clamp(-50,50)).saturating_add(99)/100;
    (cost/1000,(cost%1000)/100,(cost%100)/10,cost%10)
}
pub fn adjusted_stock(quantity:i64,shortage:i64)->i64 {
    quantity.max(0).saturating_mul(100-shortage.clamp(0,75))/100
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn bounded_market(){assert_eq!(adjusted_price(0,1,0,0,50),(0,1,5,0));assert_eq!(adjusted_price(0,1,0,0,-90),(0,0,5,0));assert_eq!(adjusted_stock(10,30),7);}
}
