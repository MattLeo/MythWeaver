use anyhow::Result;
use sqlx::SqlitePool;
use uuid::Uuid;
use crate::models::*;
use super::memory::{self, NewFact};

// ─── Names ────────────────────────────────────────────────────────────────────
// Each person and place has one identity. Names are matched exactly first, then
// by whole words, so "Mira" finds "Mira Thornfield" but "Al" never finds Aldric.

pub const NPC_ROLES: [&str; 8] =
    ["civilian", "merchant", "official", "guard", "quest_giver", "criminal", "adventurer", "monster"];

#[derive(Debug)]
pub enum Match<T> {
    One(T),
    /// Several share the name. Holds "Name (id)" for each.
    Several(Vec<String>),
    None,
}

pub fn norm(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
}

fn words(name: &str) -> Vec<String> {
    norm(name)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && *w != "the")
        .map(str::to_string)
        .collect()
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Alias {
    pub entity_type: String,
    pub entity_id: String,
    pub alias: String,
    pub alias_norm: String,
}

pub async fn aliases(pool: &SqlitePool, campaign_id: &str) -> Result<Vec<Alias>> {
    Ok(sqlx::query_as::<_, Alias>(
        "SELECT entity_type, entity_id, alias, alias_norm FROM entity_aliases WHERE campaign_id = ?"
    )
    .bind(campaign_id).fetch_all(pool).await?)
}

/// Adds another name for a person or place. Fails if someone else has it.
pub async fn add_alias(
    pool: &SqlitePool, campaign_id: &str, entity_type: &str, entity_id: &str, alias: &str,
) -> Result<()> {
    let alias_norm = norm(alias);
    if alias_norm.is_empty() {
        anyhow::bail!("A name cannot be blank");
    }
    sqlx::query(
        "INSERT OR IGNORE INTO entity_aliases (campaign_id, entity_type, entity_id, alias, alias_norm)
         VALUES (?, ?, ?, ?, ?)"
    )
    .bind(campaign_id).bind(entity_type).bind(entity_id).bind(alias.trim()).bind(&alias_norm)
    .execute(pool).await?;
    let owner: String = sqlx::query_scalar(
        "SELECT entity_id FROM entity_aliases WHERE campaign_id = ? AND entity_type = ? AND alias_norm = ?"
    )
    .bind(campaign_id).bind(entity_type).bind(&alias_norm)
    .fetch_one(pool).await?;
    if owner != entity_id {
        anyhow::bail!("'{}' is already the name of another {}", alias.trim(), entity_type);
    }
    Ok(())
}

async fn match_name(
    pool: &SqlitePool, campaign_id: &str, entity_type: &str, name: &str,
) -> Result<Match<String>> {
    let wanted = norm(name);
    if wanted.is_empty() {
        return Ok(Match::None);
    }
    let all: Vec<Alias> = aliases(pool, campaign_id).await?
        .into_iter().filter(|a| a.entity_type == entity_type).collect();
    if let Some(a) = all.iter().find(|a| a.alias_norm == wanted) {
        return Ok(Match::One(a.entity_id.clone()));
    }
    let wanted = words(name);
    let mut hits: Vec<&Alias> = vec![];
    for a in &all {
        let have = words(&a.alias);
        if !wanted.is_empty() && wanted.iter().all(|w| have.contains(w))
            && !hits.iter().any(|h| h.entity_id == a.entity_id)
        {
            hits.push(a);
        }
    }
    Ok(match hits.as_slice() {
        [] => Match::None,
        [one] => Match::One(one.entity_id.clone()),
        many => Match::Several(many.iter().map(|a| format!("{} ({})", a.alias, a.entity_id)).collect()),
    })
}

/// The town or city a place belongs to, found by following its connections.
/// Falls back to the place itself in the wilderness.
pub async fn settlement_of(pool: &SqlitePool, location_id: &str) -> Result<String> {
    let mut frontier = vec![location_id.to_string()];
    let mut seen = frontier.clone();
    for _ in 0..3 {
        let mut next = vec![];
        for id in &frontier {
            let kind: Option<String> = sqlx::query_scalar("SELECT location_type FROM locations WHERE id = ?")
                .bind(id).fetch_optional(pool).await?;
            match kind.as_deref() {
                Some("city" | "town" | "village") => return Ok(id.clone()),
                // Only rooms, buildings and districts belong to a town. A forest
                // next to one does not.
                Some("building" | "room" | "area") => {}
                _ => continue,
            }
            for l in get_connected_locations(pool, id).await? {
                if !seen.contains(&l.id) {
                    seen.push(l.id.clone());
                    next.push(l.id);
                }
            }
        }
        frontier = next;
    }
    Ok(location_id.to_string())
}

/// Everyone in a town, including inside its buildings.
pub async fn npcs_in_settlement(pool: &SqlitePool, campaign_id: &str, settlement: &str) -> Result<Vec<Npc>> {
    let all = sqlx::query_as::<_, Npc>(
        "SELECT * FROM npcs WHERE campaign_id = ? AND current_location_id IS NOT NULL ORDER BY rowid"
    )
    .bind(campaign_id).fetch_all(pool).await?;
    let mut town_of: std::collections::HashMap<String, String> = Default::default();
    let mut found = vec![];
    for npc in all {
        let Some(at) = npc.current_location_id.clone() else { continue };
        if !town_of.contains_key(&at) {
            let town = settlement_of(pool, &at).await?;
            town_of.insert(at.clone(), town);
        }
        if town_of[&at] == settlement {
            found.push(npc);
        }
    }
    Ok(found)
}

// ─── Locations ────────────────────────────────────────────────────────────────

pub async fn create_location(
    pool: &SqlitePool,
    campaign_id: &str,
    name: &str,
    location_type: &str,
    description: &str,
    notes: Option<&str>,
) -> Result<Location> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO locations (id, campaign_id, name, location_type, description, notes)
         VALUES (?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(name)
    .bind(location_type)
    .bind(description)
    .bind(notes)
    .execute(pool)
    .await?;
    add_alias(pool, campaign_id, "location", &id, name).await?;

    get_location(pool, &id).await?.ok_or_else(|| anyhow::anyhow!("Location not found after creation"))
}

pub async fn get_location(pool: &SqlitePool, id: &str) -> Result<Option<Location>> {
    Ok(sqlx::query_as::<_, Location>("SELECT * FROM locations WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?)
}

/// Finds a location by id or name.
pub async fn find_location(pool: &SqlitePool, campaign_id: &str, identifier: &str) -> Result<Match<Location>> {
    if let Some(l) = get_location(pool, identifier).await? {
        if l.campaign_id == campaign_id {
            return Ok(Match::One(l));
        }
    }
    Ok(match match_name(pool, campaign_id, "location", identifier).await? {
        Match::One(id) => get_location(pool, &id).await?.map_or(Match::None, Match::One),
        Match::Several(names) => Match::Several(names),
        Match::None => Match::None,
    })
}

pub async fn update_location(
    pool: &SqlitePool,
    campaign_id: &str,
    id: &str,
    description: Option<&str>,
    state: Option<&str>,
    note: Option<&str>,
    turn_id: Option<&str>,
) -> Result<Location> {
    let old = get_location(pool, id).await?.filter(|l| l.campaign_id == campaign_id)
        .ok_or_else(|| anyhow::anyhow!("No location has the id '{id}'. Call query_location to get it."))?;

    sqlx::query(
        "UPDATE locations SET
            description = COALESCE(?, description),
            state = COALESCE(?, state),
            updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(description)
    .bind(state)
    .bind(id)
    .execute(pool)
    .await?;

    if let Some(state) = state.filter(|s| old.state.as_deref() != Some(*s)) {
        let content = format!("{} is now: {state}", old.name);
        let mut fact = NewFact::new("storyteller", "location", Some(id), &old.name, &content);
        fact.attribute = Some("state");
        fact.turn_id = turn_id;
        memory::record(pool, campaign_id, fact).await?;
    }
    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
        let mut fact = NewFact::new("storyteller", "location", Some(id), &old.name, note);
        fact.turn_id = turn_id;
        memory::record(pool, campaign_id, fact).await?;
    }
    get_location(pool, id).await?.ok_or_else(|| anyhow::anyhow!("Location disappeared"))
}

pub async fn get_connected_locations(
    pool: &SqlitePool,
    location_id: &str,
) -> Result<Vec<Location>> {
    Ok(sqlx::query_as::<_, Location>(
        "SELECT l.* FROM locations l
         JOIN location_connections lc ON (lc.to_location = l.id OR lc.from_location = l.id)
         WHERE (lc.from_location = ? OR lc.to_location = ?)
           AND l.id != ?
           AND lc.is_hidden = 0"
    )
    .bind(location_id)
    .bind(location_id)
    .bind(location_id)
    .fetch_all(pool)
    .await?)
}

pub async fn connect_locations(
    pool: &SqlitePool,
    campaign_id: &str,
    from_id: &str,
    to_id: &str,
    travel_notes: Option<&str>,
) -> Result<()> {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO location_connections (id, campaign_id, from_location, to_location, travel_notes)
         VALUES (?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(from_id)
    .bind(to_id)
    .bind(travel_notes)
    .execute(pool)
    .await?;

    Ok(())
}

// ─── NPCs ─────────────────────────────────────────────────────────────────────

pub async fn create_npc(
    pool: &SqlitePool,
    campaign_id: &str,
    name: &str,
    race: Option<&str>,
    occupation: Option<&str>,
    description: &str,
    personality: Option<&str>,
    disposition: &str,
    location_id: Option<&str>,
    role: Option<&str>,
) -> Result<Npc> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO npcs (id, campaign_id, name, race, occupation, description, personality, disposition, current_location_id, role)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(name)
    .bind(race)
    .bind(occupation)
    .bind(description)
    .bind(personality)
    .bind(disposition)
    .bind(location_id)
    .bind(role)
    .execute(pool)
    .await?;
    add_alias(pool, campaign_id, "npc", &id, name).await?;

    get_npc(pool, &id).await?.ok_or_else(|| anyhow::anyhow!("NPC not found after creation"))
}

pub async fn get_npc(pool: &SqlitePool, id: &str) -> Result<Option<Npc>> {
    Ok(sqlx::query_as::<_, Npc>("SELECT * FROM npcs WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?)
}

/// Finds an NPC by exact name or alias only.
pub async fn find_npc_exact(pool: &SqlitePool, campaign_id: &str, name: &str) -> Result<Option<Npc>> {
    Ok(sqlx::query_as::<_, Npc>(
        "SELECT n.* FROM npcs n JOIN entity_aliases a ON a.entity_id = n.id
         WHERE a.campaign_id = ? AND a.entity_type = 'npc' AND a.alias_norm = ?"
    )
    .bind(campaign_id).bind(norm(name)).fetch_optional(pool).await?)
}

/// Finds an NPC by id or name.
pub async fn find_npc(pool: &SqlitePool, campaign_id: &str, identifier: &str) -> Result<Match<Npc>> {
    if let Some(n) = get_npc(pool, identifier).await? {
        if n.campaign_id == campaign_id {
            return Ok(Match::One(n));
        }
    }
    Ok(match match_name(pool, campaign_id, "npc", identifier).await? {
        Match::One(id) => get_npc(pool, &id).await?.map_or(Match::None, Match::One),
        Match::Several(names) => Match::Several(names),
        Match::None => Match::None,
    })
}

pub async fn get_npcs_at_location(
    pool: &SqlitePool,
    location_id: &str,
) -> Result<Vec<Npc>> {
    Ok(sqlx::query_as::<_, Npc>(
        "SELECT * FROM npcs WHERE current_location_id = ? AND is_hidden = 0"
    )
    .bind(location_id)
    .fetch_all(pool)
    .await?)
}

#[derive(Debug, Default)]
pub struct NpcChange<'a> {
    pub disposition: Option<&'a str>,
    pub location_id: Option<&'a str>,
    pub is_alive: Option<bool>,
    /// Added to the fact log. Earlier notes are kept.
    pub note: Option<&'a str>,
    pub alias: Option<&'a str>,
    pub role: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub source: &'a str,
}

/// Changes an NPC and records what changed in the fact log.
pub async fn update_npc(pool: &SqlitePool, campaign_id: &str, id: &str, change: NpcChange<'_>) -> Result<Npc> {
    let old = get_npc(pool, id).await?.filter(|n| n.campaign_id == campaign_id)
        .ok_or_else(|| anyhow::anyhow!("No NPC has the id '{id}'. Call query_npc to get it."))?;
    let source = if change.source.is_empty() { "storyteller" } else { change.source };

    sqlx::query(
        "UPDATE npcs SET
            disposition = COALESCE(?, disposition),
            current_location_id = COALESCE(?, current_location_id),
            is_alive = COALESCE(?, is_alive),
            role = COALESCE(?, role),
            updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(change.disposition)
    .bind(change.location_id)
    .bind(change.is_alive)
    .bind(change.role)
    .bind(id)
    .execute(pool)
    .await?;

    if let Some(alias) = change.alias {
        add_alias(pool, campaign_id, "npc", id, alias).await?;
    }

    let mut facts: Vec<(Option<&str>, String, i64)> = vec![];
    if let Some(new) = change.disposition.filter(|d| *d != old.disposition) {
        facts.push((Some("disposition"),
            format!("{} went from {} to {new} toward the player.", old.name, old.disposition), 2));
    }
    if let Some(alive) = change.is_alive.filter(|a| *a != old.is_alive) {
        let state = if alive { "is alive after all" } else { "is dead" };
        facts.push((Some("alive"), format!("{} {state}.", old.name), 3));
    }
    if let Some(note) = change.note.filter(|n| !n.trim().is_empty()) {
        facts.push((None, note.to_string(), 2));
    }
    for (attribute, content, importance) in &facts {
        let mut fact = NewFact::new(source, "npc", Some(id), &old.name, content);
        fact.attribute = *attribute;
        fact.importance = *importance;
        fact.turn_id = change.turn_id;
        memory::record(pool, campaign_id, fact).await?;
    }
    get_npc(pool, id).await?.ok_or_else(|| anyhow::anyhow!("NPC disappeared"))
}

// ─── World Facts ──────────────────────────────────────────────────────────────

pub async fn add_world_fact(
    pool: &SqlitePool,
    campaign_id: &str,
    category: Option<&str>,
    title: &str,
    content: &str,
    tags: Option<&str>,
) -> Result<WorldFact> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO world_facts (id, campaign_id, category, title, content, tags)
         VALUES (?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(category)
    .bind(title)
    .bind(content)
    .bind(tags)
    .execute(pool)
    .await?;

    let mut fact = NewFact::new("storyteller", "world", None, title, content);
    fact.importance = 2;
    memory::record(pool, campaign_id, fact).await?;

    get_world_fact(pool, &id).await?.ok_or_else(|| anyhow::anyhow!("World fact not found after creation"))
}

pub async fn get_world_fact(pool: &SqlitePool, id: &str) -> Result<Option<WorldFact>> {
    Ok(sqlx::query_as::<_, WorldFact>("SELECT * FROM world_facts WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?)
}

// ─── Abilities ────────────────────────────────────────────────────────────────

pub async fn create_ability(
    pool: &SqlitePool,
    campaign_id: &str,
    owner_type: &str,
    owner_id: &str,
    name: &str,
    description: Option<&str>,
    max_uses: i64,
    refresh_type: &str,
) -> Result<Ability> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO abilities (id, campaign_id, owner_type, owner_id, name, description, current_uses, max_uses, refresh_type)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(owner_type)
    .bind(owner_id)
    .bind(name)
    .bind(description)
    .bind(max_uses)
    .bind(max_uses)
    .bind(refresh_type)
    .execute(pool)
    .await?;

    Ok(sqlx::query_as::<_, Ability>("SELECT * FROM abilities WHERE id = ?")
        .bind(&id)
        .fetch_one(pool)
        .await?)
}

pub async fn get_abilities(
    pool: &SqlitePool,
    owner_id: &str,
    owner_type: &str,
) -> Result<Vec<Ability>> {
    Ok(sqlx::query_as::<_, Ability>(
        "SELECT * FROM abilities WHERE owner_id = ? AND owner_type = ?"
    )
    .bind(owner_id)
    .bind(owner_type)
    .fetch_all(pool)
    .await?)
}

pub async fn use_ability(
    pool: &SqlitePool,
    ability_id: &str,
    uses: i64,
) -> Result<i64> {
    let ability = sqlx::query_as::<_, Ability>("SELECT * FROM abilities WHERE id = ?")
        .bind(ability_id)
        .fetch_one(pool)
        .await?;

    let new_uses = (ability.current_uses - uses).max(0);

    sqlx::query("UPDATE abilities SET current_uses = ? WHERE id = ?")
        .bind(new_uses)
        .bind(ability_id)
        .execute(pool)
        .await?;

    Ok(new_uses)
}

pub async fn refresh_abilities(
    pool: &SqlitePool,
    owner_id: &str,
    owner_type: &str,
    rest: RestType,
) -> Result<()> {
    if rest == RestType::Long {
        // Long rest refreshes everything
        sqlx::query(
            "UPDATE abilities SET current_uses = max_uses
             WHERE owner_id = ? AND owner_type = ?
               AND refresh_type IN ('short_rest', 'long_rest')"
        )
        .bind(owner_id)
        .bind(owner_type)
        .execute(pool)
        .await?;
    } else {
        // Short rest only refreshes short_rest abilities
        sqlx::query(
            "UPDATE abilities SET current_uses = max_uses
             WHERE owner_id = ? AND owner_type = ?
               AND refresh_type = 'short_rest'"
        )
        .bind(owner_id)
        .bind(owner_type)
        .execute(pool)
        .await?;
    }

    Ok(())
}