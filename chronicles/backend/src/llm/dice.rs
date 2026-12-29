use anyhow::{anyhow, Result};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;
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
    #[serde(default)] pub raw_rolls: Vec<i64>,
    #[serde(default)] pub effective_roll: i64,
    #[serde(default)] pub mode: String,
    #[serde(default)] pub modifiers: Vec<String>,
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
pub fn valid_skill(skill:&str)->bool{ability_for(&skill.trim().to_lowercase()).is_some()}
fn choose(rolls:&[i64],adv:bool,disadv:bool)->i64{
    match (adv,disadv){(true,false)=>*rolls.iter().max().unwrap_or(&1),(false,true)=>*rolls.iter().min().unwrap_or(&1),_=>rolls[0]}
}
fn target_matches(target:&str,key:&str,kind:&str,ability:&str)->bool{
    let t=target.trim().to_lowercase();
    t=="all"||t==key||t==kind||t==ability||t==match ability{"str"=>"strength","dex"=>"dexterity","con"=>"constitution","int"=>"intelligence","wis"=>"wisdom",_=>"charisma"}
}
#[derive(sqlx::FromRow)]
struct Effect{id:String,label:String,target:String,kind:String,value:i64,remaining_uses:Option<i64>}
pub async fn resolve(pool:&mut SqliteConnection,p:&Player,call:&ToolCall)->Result<RollRequest>{
    let skill=call.input["skill"].as_str().ok_or_else(||anyhow!("Skill required"))?.trim();
    let key=skill.to_lowercase();
    let (ability,kind)=ability_for(&key).ok_or_else(||anyhow!("Unknown skill or saving throw: {}",skill))?;
    if call.input["die"].as_str()!=Some("d20"){return Err(anyhow!("Ability checks require a d20"));}
    let dc=call.input["dc"].as_i64().filter(|dc|(1..=30).contains(dc)).ok_or_else(||anyhow!("DC must be an integer from 1 to 30"))?;
    let score=match ability {"str"=>p.str,"dex"=>p.dex,"con"=>p.con,"int"=>p.int,"wis"=>p.wis,_=>p.cha};
    let prof_name=key.strip_suffix(" saving throw").unwrap_or(&key);
    let proficiency:Option<i64>=sqlx::query_scalar("SELECT MAX(CASE WHEN expertise=1 THEN 2 ELSE 1 END) FROM proficiencies WHERE player_id=? AND campaign_id=? AND proficiency_type=? AND lower(name)=?")
        .bind(&p.id).bind(&p.campaign_id).bind(kind).bind(prof_name).fetch_one(&mut *pool).await?;
    let proficiency=proficiency.unwrap_or(0);
    let base=(score-10).div_euclid(2);
    let mut modifier=base+proficiency*p.proficiency_bonus;
    let mut modifiers=vec![format!("Ability {:+}",base)];
    if proficiency>0{modifiers.push(format!("Proficiency {:+}",proficiency*p.proficiency_bonus));}
    if p.class=="Bard" && p.level>=2 && kind!="saving_throw" && proficiency==0{
        let bonus=p.proficiency_bonus/2;modifier+=bonus;modifiers.push(format!("Jack of All Trades {:+}",bonus));
    }
    // Cleric Thaumaturge / Druid Magician orders are stored as named abilities.
    if (p.class=="Cleric"&&matches!(key.as_str(),"arcana"|"religion"))||(p.class=="Druid"&&matches!(key.as_str(),"arcana"|"nature")){
        let order=if p.class=="Cleric"{"%thaumaturge%"}else{"%magician%"};
        let present:i64=sqlx::query_scalar("SELECT COUNT(*) FROM abilities WHERE campaign_id=? AND owner_id=? AND (lower(name) LIKE ? OR lower(description) LIKE ?)").bind(&p.campaign_id).bind(&p.id).bind(order).bind(order).fetch_one(&mut *pool).await?;
        if present>0{let bonus=((p.wis-10).div_euclid(2)).max(1);modifier+=bonus;modifiers.push(format!("Divine/Primal Order {:+}",bonus));}
    }
    let mode=call.input["mode"].as_str().unwrap_or("normal");
    if !matches!(mode,"normal"|"advantage"|"disadvantage"){return Err(anyhow!("Invalid check mode"))}
    let(mut adv,mut disadv)=(mode=="advantage",mode=="disadvantage");
    if adv||disadv{modifiers.push(format!("Situational {}",mode));}
    let active:Vec<(String,String)>=sqlx::query_as("SELECT name,effect_type FROM active_effects WHERE campaign_id=? AND target_id=? AND target_type='player' AND (duration_type!='rounds' OR duration_value>0)").bind(&p.campaign_id).bind(&p.id).fetch_all(&mut *pool).await?;
    let mut bless=false;let mut bane=false;
    for (name,kind_of_effect) in active{
        let n=name.to_lowercase();
        if (kind=="saving_throw"&&kind_of_effect=="advantage_save")||(ability=="str"&&n=="rage"){adv=true;modifiers.push(name.clone());}
        if kind=="saving_throw"&&kind_of_effect=="disadvantage_save"{disadv=true;modifiers.push(name.clone());}
        if kind=="saving_throw"&&n=="bless"{bless=true;}
        if kind=="saving_throw"&&n=="bane"{bane=true;}
    }
    let equipment:Vec<(String,String,Option<String>)>=sqlx::query_as("SELECT i.name,e.effect_type,e.target FROM item_effects e JOIN items i ON i.id=e.item_id WHERE i.campaign_id=? AND i.owner_type='player' AND i.owner_id=? AND i.is_equipped=1 AND e.effect_type IN ('advantage_on','disadvantage_on')").bind(&p.campaign_id).bind(&p.id).fetch_all(&mut *pool).await?;
    for (name,effect,target) in equipment{if let Some(t)=target{if target_matches(&t,&key,kind,ability){if effect=="advantage_on"{adv=true}else{disadv=true};modifiers.push(name);}}}
    let day:Option<i64>=sqlx::query_scalar("SELECT current_day FROM campaign_time WHERE campaign_id=?").bind(&p.campaign_id).fetch_optional(&mut *pool).await?;
    let effects=sqlx::query_as::<_,Effect>("SELECT id,label,target,kind,value,remaining_uses FROM check_effects WHERE campaign_id=? AND player_id=? AND (expires_day IS NULL OR expires_day>=?) AND (remaining_uses IS NULL OR remaining_uses>0) ORDER BY id").bind(&p.campaign_id).bind(&p.id).bind(day.unwrap_or(1)).fetch_all(&mut *pool).await?;
    let mut consume=vec![];
    for effect in effects{
        if !target_matches(&effect.target,&key,kind,ability){continue}
        match effect.kind.as_str(){
            "advantage"=>{adv=true;modifiers.push(effect.label.clone());},
            "disadvantage"=>{disadv=true;modifiers.push(effect.label.clone());},
            "flat"=>{modifier+=effect.value;modifiers.push(format!("{} {:+}",effect.label,effect.value));},
            "bonus_d4"|"penalty_d4"=>{let delta=rand::thread_rng().gen_range(1..=4)*(if effect.kind=="bonus_d4"{1}else{-1});modifier+=delta;modifiers.push(format!("{} {:+} (d4)",effect.label,delta));},
            _=>continue
        }
        if effect.remaining_uses.is_some(){consume.push(effect.id);}
    }
    if bless{let n=rand::thread_rng().gen_range(1..=4);modifier+=n;modifiers.push(format!("Bless +{} (d4)",n));}
    if bane{let n=rand::thread_rng().gen_range(1..=4);modifier-=n;modifiers.push(format!("Bane -{} (d4)",n));}
    let mode=match (adv,disadv){(true,false)=>"advantage",(false,true)=>"disadvantage",_=>"normal"};
    let raw_rolls=if adv!=disadv{vec![rand::thread_rng().gen_range(1..=20),rand::thread_rng().gen_range(1..=20)]}else{vec![rand::thread_rng().gen_range(1..=20)]};
    let result=choose(&raw_rolls,adv,disadv);
    let effective_roll=if p.class=="Rogue"&&p.level>=7&&proficiency>0&&kind!="saving_throw"&&result<10{modifiers.push("Reliable Talent: minimum d20 of 10".into());10}else{result};
    let total=effective_roll+modifier;
    // The caller commits consumption and the persisted roll in the same transaction.
    for id in consume{sqlx::query("UPDATE check_effects SET remaining_uses=remaining_uses-1 WHERE id=? AND remaining_uses>0").bind(id).execute(&mut *pool).await?;}
    Ok(RollRequest{tool_call_id:call.id.clone(),die:"d20".into(),skill:skill.into(),dc,reason:call.input["reason"].as_str().unwrap_or("").into(),result,modifier,total,success:total>=dc,raw_rolls,effective_roll,mode:mode.into(),modifiers})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn skills_map(){assert_eq!(ability_for("persuasion"),Some(("cha","skill")));assert_eq!(ability_for("constitution saving throw"),Some(("con","saving_throw")));assert_eq!(ability_for("invented"),None);}
    #[test] fn negative_modifiers_floor(){assert_eq!((9i64-10).div_euclid(2),-1);}
    #[test] fn advantage_and_cancellation(){assert_eq!(choose(&[3,18],true,false),18);assert_eq!(choose(&[3,18],false,true),3);assert_eq!(choose(&[3],true,true),3);}
    #[test] fn targeted_effects(){assert!(target_matches("saving_throw","wisdom saving throw","saving_throw","wis"));assert!(!target_matches("perception","stealth","skill","dex"));}
}
