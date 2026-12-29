//! Skill checks and saving throws. The storyteller picks the difficulty, the
//! player rolls, and this file decides the result.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::db::fighter;
use crate::models::{Player, Proficiency};

/// A roll the player owes. Kept by the backend, which never trusts the
/// difficulty or modifier that comes back with the result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollRequest {
    pub tool_call_id: String,
    pub die: String,
    pub skill: String,
    pub dc: i64,
    pub reason: String,
    pub modifier: i64,
    /// Where the modifier comes from, such as "DEX +3, proficiency +2".
    pub modifier_detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    pub skill: String,
    pub roll: i64,
    pub modifier: i64,
    pub total: i64,
    pub dc: i64,
    pub success: bool,
    /// Above zero for a success, below zero for a failure.
    pub margin: i64,
}

pub fn sides(die: &str) -> i64 {
    die.trim_start_matches(['d', 'D']).parse().ok().filter(|s| *s > 0).unwrap_or(20)
}

impl RollRequest {
    pub fn judge(&self, roll: i64) -> Verdict {
        let roll = roll.clamp(1, sides(&self.die));
        let total = roll + self.modifier;
        Verdict {
            skill: self.skill.clone(),
            roll,
            modifier: self.modifier,
            total,
            dc: self.dc,
            success: total >= self.dc,
            margin: total - self.dc,
        }
    }
}

impl Verdict {
    /// What the player and the message history see.
    pub fn line(&self) -> String {
        format!("[{}: {} {:+} = {} vs DC {}. {}]", self.skill, self.roll, self.modifier, self.total, self.dc,
            if self.success { "Success" } else { "Failure" })
    }
}

/// The modifier a character adds to a named check, and a readable breakdown.
pub async fn modifier_for(pool: &SqlitePool, player: &Player, skill: &str, die: &str) -> Result<(i64, String)> {
    if sides(die) != 20 {
        return Ok((0, String::new()));
    }
    let proficiencies = fighter::get_proficiencies(pool, &player.id).await?;
    Ok(modifier(player, &proficiencies, skill))
}

fn modifier(player: &Player, proficiencies: &[Proficiency], skill: &str) -> (i64, String) {
    let wanted = skill.to_lowercase();
    let save = wanted.contains("sav");
    let named = SKILLS.iter().find(|(name, _)| wanted.contains(name));
    let ability = if save { None } else { named.map(|(_, a)| *a) }
        .or_else(|| ABILITIES.iter().find(|(short, long)| {
            wanted.contains(long) || wanted.split(|c: char| !c.is_alphabetic()).any(|w| w == *short)
        }).map(|(short, _)| *short));
    let Some(ability) = ability else { return (0, String::new()) };

    let from_ability = Player::modifier(match ability {
        "str" => player.str,
        "dex" => player.dex,
        "con" => player.con,
        "int" => player.int,
        "wis" => player.wis,
        _ => player.cha,
    });
    let mut total = from_ability;
    let mut detail = format!("{} {from_ability:+}", ability.to_uppercase());

    let long = ABILITIES.iter().find(|(s, _)| *s == ability).map_or("", |(_, l)| *l);
    let known = proficiencies.iter().find(|p| {
        let name = p.name.to_lowercase();
        if save {
            p.proficiency_type == "saving_throw" && (name == ability || name == long)
        } else {
            p.proficiency_type == "skill" && named.is_some_and(|(n, _)| name == *n)
        }
    });
    let class_save = save && class_saves(&player.class).contains(&ability);
    if known.is_some() || class_save {
        let expert = known.is_some_and(|p| p.expertise);
        let bonus = player.proficiency_bonus * if expert { 2 } else { 1 };
        total += bonus;
        detail += &format!(", {} {bonus:+}", if expert { "expertise" } else { "proficiency" });
    }
    (total, detail)
}

const ABILITIES: [(&str, &str); 6] = [
    ("str", "strength"), ("dex", "dexterity"), ("con", "constitution"),
    ("int", "intelligence"), ("wis", "wisdom"), ("cha", "charisma"),
];

const SKILLS: [(&str, &str); 18] = [
    ("athletics", "str"),
    ("acrobatics", "dex"), ("sleight of hand", "dex"), ("stealth", "dex"),
    ("arcana", "int"), ("history", "int"), ("investigation", "int"), ("nature", "int"), ("religion", "int"),
    ("animal handling", "wis"), ("insight", "wis"), ("medicine", "wis"), ("perception", "wis"), ("survival", "wis"),
    ("deception", "cha"), ("intimidation", "cha"), ("performance", "cha"), ("persuasion", "cha"),
];

fn class_saves(class: &str) -> [&'static str; 2] {
    match class {
        "Barbarian" | "Fighter" => ["str", "con"],
        "Bard" => ["dex", "cha"],
        "Cleric" | "Paladin" | "Warlock" => ["wis", "cha"],
        "Druid" | "Wizard" => ["int", "wis"],
        "Monk" | "Ranger" => ["str", "dex"],
        "Rogue" => ["dex", "int"],
        "Sorcerer" => ["con", "cha"],
        _ => ["", ""],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_decides_the_result() {
        let r = RollRequest {
            tool_call_id: "t".into(), die: "d20".into(), skill: "Stealth".into(), dc: 12,
            reason: String::new(), modifier: 4, modifier_detail: String::new(),
        };
        let v = r.judge(9);
        assert!(v.success);
        assert_eq!((v.total, v.margin), (13, 1));
        assert_eq!(v.line(), "[Stealth: 9 +4 = 13 vs DC 12. Success]");
        assert_eq!(r.judge(99).roll, 20);
        assert!(!r.judge(1).success);
    }

    #[test]
    fn ability_scores_below_ten_round_down() {
        assert_eq!(Player::modifier(9), -1);
        assert_eq!(Player::modifier(8), -1);
        assert_eq!(Player::modifier(10), 0);
        assert_eq!(Player::modifier(15), 2);
    }
}
