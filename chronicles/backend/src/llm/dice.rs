use anyhow::{anyhow, Result};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use crate::models::Player;
use super::ToolCall;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollRequest {
    pub tool_call_id: String,
    pub die: String,
    pub skill: String,
    pub dc: i64,
    pub reason: String,
    pub result: i64,
    pub modifier: i64,
    pub total: i64,
    pub success: bool,
}

fn ability_for(skill:&str)->Option<(&'static str,&'static str)> {
    Some(match skill {
        "athletics"=>("str","skill"),
        "acrobatics"|"sleight of hand"|"stealth"=>("dex","skill"),
        "arcana"|"history"|"investigation"|"nature"|"religion"=>("int","skill"),
        "animal handling"|"insight"|"medicine"|"perception"|"survival"=>("wis","skill"),
        "deception"|"intimidation"|"performance"|"persuasion"=>("cha","skill"),
        "strength saving throw"=>("str","saving_throw"),
        "dexterity saving throw"=>("dex","saving_throw"),
        "constitution saving throw"=>("con","saving_throw"),
        "intelligence saving throw"=>("int","saving_throw"),
        "wisdom saving throw"=>("wis","saving_throw"),
        "charisma saving throw"=>("cha","saving_throw"),
        "strength"|"strength check"=>("str","ability"),
        "dexterity"|"dexterity check"=>("dex","ability"),
        "constitution"|"constitution check"=>("con","ability"),
        "intelligence"|"intelligence check"=>("int","ability"),
        "wisdom"|"wisdom check"=>("wis","ability"),
        "charisma"|"charisma check"=>("cha","ability"),
        _=>return None,
    })
}
pub async fn resolve(pool:&SqlitePool, p:&Player, call:&ToolCall)->Result<RollRequest>{
    let skill=call.input["skill"].as_str().ok_or_else(||anyhow!("Skill required"))?.trim();
    let key=skill.to_lowercase();
    let (ability,kind)=ability_for(&key).ok_or_else(||anyhow!("Unknown skill or saving throw: {}",skill))?;
    if call.input["die"].as_str()!=Some("d20"){return Err(anyhow!("Ability checks require a d20"));}
    let dc=call.input["dc"].as_i64().filter(|dc|(1..=30).contains(dc)).ok_or_else(||anyhow!("DC must be an integer from 1 to 30"))?;
    let score=match ability {"str"=>p.str,"dex"=>p.dex,"con"=>p.con,"int"=>p.int,"wis"=>p.wis,_=>p.cha};
    let prof_name=key.strip_suffix(" saving throw").unwrap_or(&key);
    let proficiency:Option<i64>=sqlx::query_scalar("SELECT MAX(CASE WHEN expertise=1 THEN 2 ELSE 1 END) FROM proficiencies WHERE player_id=? AND campaign_id=? AND proficiency_type=? AND lower(name)=?")
        .bind(&p.id).bind(&p.campaign_id).bind(kind).bind(prof_name).fetch_one(pool).await?;
    let modifier=(score-10).div_euclid(2)+proficiency.unwrap_or(0)*p.proficiency_bonus;
    let result=rand::thread_rng().gen_range(1..=20);
    let total=result+modifier;
    Ok(RollRequest{tool_call_id:call.id.clone(),die:"d20".into(),skill:skill.into(),dc,reason:call.input["reason"].as_str().unwrap_or("").into(),result,modifier,total,success:total>=dc})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn skills_map(){assert_eq!(ability_for("persuasion"),Some(("cha","skill")));assert_eq!(ability_for("constitution saving throw"),Some(("con","saving_throw")));assert_eq!(ability_for("invented"),None);}
    #[test] fn negative_modifiers_floor(){assert_eq!((9i64-10).div_euclid(2),-1);}
}
