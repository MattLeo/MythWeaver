use anyhow::Result;
use sqlx::SqlitePool;
use uuid::Uuid;
use crate::models::*;

// ─── Time ─────────────────────────────────────────────────────────────────────

pub async fn init_campaign_time(pool: &SqlitePool, campaign_id: &str) -> Result<CampaignTime> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT OR IGNORE INTO campaign_time (id, campaign_id) VALUES (?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .execute(pool)
    .await?;

    get_campaign_time(pool, campaign_id).await?
        .ok_or_else(|| anyhow::anyhow!("Failed to init campaign time"))
}

pub async fn get_campaign_time(pool: &SqlitePool, campaign_id: &str) -> Result<Option<CampaignTime>> {
    let mut tx = pool.begin().await?;
    let value = get_campaign_time_on(&mut *tx, campaign_id).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn get_campaign_time_on(pool: &mut sqlx::SqliteConnection, campaign_id: &str) -> Result<Option<CampaignTime>> {
    Ok(sqlx::query_as::<_, CampaignTime>(
        "SELECT * FROM campaign_time WHERE campaign_id = ?"
    )
    .bind(campaign_id)
    .fetch_optional(&mut *pool)
    .await?)
}

pub const DAY_SECONDS:i64=86_400;
pub const MAX_ADVANCE_SECONDS:i64=30*DAY_SECONDS;
pub const SHORT_REST_SECONDS:i64=3_600;
pub const LONG_REST_SECONDS:i64=28_800;
pub const COMBAT_ROUND_SECONDS:i64=6;
pub const SHOP_VISIT_SECONDS:i64=600;

#[derive(Debug,PartialEq,Eq)]
pub struct ClockParts {
    pub day:i64,pub hour:i64,pub minute:i64,pub second:i64,pub period:&'static str,pub season:&'static str,
}
pub fn parts(elapsed:i64)->ClockParts{
    let day=elapsed/DAY_SECONDS+1;
    let hour=(elapsed%DAY_SECONDS)/3600;
    let minute=(elapsed%3600)/60;
    let second=elapsed%60;
    let period=match hour {5..=6=>"dawn",7..=10=>"morning",11..=13=>"midday",14..=16=>"afternoon",17..=18=>"dusk",19..=20=>"evening",21..=22=>"night",_=>"deep_night"};
    let season=["spring","summer","autumn","winter"][((day-1)/90%4) as usize];
    ClockParts{day,hour,minute,second,period,season}
}
/// Validate model-proposed durations. Legacy queued steps remain readable,
/// but new activity estimates are bounded by type.
pub fn activity_seconds(args:&serde_json::Value)->Result<i64>{
    if let Some(minutes)=args["minutes"].as_i64(){
        anyhow::ensure!(args.get("steps").is_none(),"Specify minutes or legacy steps, not both");
        let limit=match args["activity"].as_str(){
            Some("waiting")=>1440,Some("investigation")=>120,Some("dialogue"|"interaction")=>60,Some("other")=>240,
            _=>anyhow::bail!("Specify a supported activity"),
        };
        anyhow::ensure!((1..=limit).contains(&minutes),"Activity duration out of range");
        Ok(minutes*60)
    }else{
        let steps=args["steps"].as_i64().ok_or_else(||anyhow::anyhow!("Elapsed minutes required"))?;
        anyhow::ensure!((1..=80).contains(&steps),"Legacy steps out of range");
        Ok(steps*10_800)
    }
}
pub async fn set_route_on(conn:&mut sqlx::SqliteConnection,cid:&str,from:&str,to:&str,distance:i64,terrain:&str)->Result<()>{
    anyhow::ensure!(from!=to,"Route endpoints must differ");
    travel_seconds(distance,terrain)?;
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM locations WHERE campaign_id=? AND id IN (?,?)").bind(cid).bind(from).bind(to).fetch_one(&mut *conn).await?;
    anyhow::ensure!(count==2,"Unknown or foreign route endpoints");
    let n=sqlx::query("UPDATE location_connections SET distance_meters=?,terrain=? WHERE campaign_id=? AND ((from_location=? AND to_location=?) OR (from_location=? AND to_location=?)) AND is_hidden=0")
        .bind(distance).bind(terrain).bind(cid).bind(from).bind(to).bind(to).bind(from).execute(&mut *conn).await?.rows_affected();
    if n==0{
        sqlx::query("INSERT INTO location_connections(id,campaign_id,from_location,to_location,distance_meters,terrain) VALUES(?,?,?,?,?,?)")
            .bind(Uuid::new_v4().to_string()).bind(cid).bind(from).bind(to).bind(distance).bind(terrain).execute(&mut *conn).await?;
    }
    Ok(())
}
/// Exact game timestamp for an explicitly scheduled date.
pub fn timestamp(day:i64,minute:i64)->Result<i64>{
    anyhow::ensure!(day>=1 && (0..1440).contains(&minute),"Invalid calendar date/time");
    (day-1).checked_mul(DAY_SECONDS).and_then(|s|s.checked_add(minute*60)).ok_or_else(||anyhow::anyhow!("Calendar date overflow"))
}
/// A fixed walking speed of 4,800 m/hour. Difficult terrain halves speed.
pub fn travel_seconds(distance:i64,terrain:&str)->Result<i64>{
    anyhow::ensure!((1..=160_000).contains(&distance),"Route distance out of range");
    let factor=match terrain {"normal"=>1,"difficult"=>2,_=>anyhow::bail!("Unknown terrain")};
    Ok((distance*factor+79)/80*60)
}
pub async fn travel_duration_on(conn:&mut sqlx::SqliteConnection,cid:&str,from:Option<&str>,to:&str)->Result<i64>{
    let Some(from)=from else{return Ok(0)};
    if from==to{return Ok(0)}
    let route:Option<(Option<i64>,String)>=sqlx::query_as("SELECT distance_meters,terrain FROM location_connections WHERE campaign_id=? AND ((from_location=? AND to_location=?) OR (from_location=? AND to_location=?)) AND is_hidden=0 ORDER BY distance_meters IS NULL,id LIMIT 1")
        .bind(cid).bind(from).bind(to).bind(to).bind(from).fetch_optional(&mut *conn).await?;
    let (distance,terrain)=route.unwrap_or((None,"normal".into()));
    travel_seconds(distance.unwrap_or(400),&terrain)
}
/// Only callers in a game-action transaction may write the clock. The day,
/// period and season are projections of the authoritative absolute timestamp.
pub async fn advance_seconds_on(conn:&mut sqlx::SqliteConnection,cid:&str,seconds:i64,reason:&str)->Result<CampaignTime>{
    anyhow::ensure!((1..=MAX_ADVANCE_SECONDS).contains(&seconds),"Elapsed duration out of range");
    let current=get_campaign_time_on(conn,cid).await?.ok_or_else(||anyhow::anyhow!("No campaign clock"))?;
    let elapsed=current.elapsed_seconds.checked_add(seconds).ok_or_else(||anyhow::anyhow!("Campaign clock overflow"))?;
    let p=parts(elapsed);
    // Initialize simulation at the pre-advance date for newly created campaigns.
    sqlx::query("INSERT OR IGNORE INTO world_clock(campaign_id,last_day) VALUES(?,?)").bind(cid).bind(current.current_day).execute(&mut *conn).await?;
    let n=sqlx::query("UPDATE campaign_time SET elapsed_seconds=?,current_day=?,time_of_day=?,season=?,updated_at=datetime('now') WHERE campaign_id=? AND elapsed_seconds=?")
        .bind(elapsed).bind(p.day).bind(p.period).bind(p.season).bind(cid).bind(current.elapsed_seconds).execute(&mut *conn).await?.rows_affected();
    anyhow::ensure!(n==1,"Campaign clock changed concurrently");
    tracing::info!("Advanced {} seconds ({}), day {} {:02}:{:02}",seconds,reason,p.day,p.hour,p.minute);
    get_campaign_time_on(conn,cid).await?.ok_or_else(||anyhow::anyhow!("Campaign clock missing"))
}
/// Single scheduler entrypoint, used by AI tools, autonomous world processing,
/// combat and shop handlers. All effects commit with the triggering action.
pub async fn tick_on(conn:&mut sqlx::SqliteConnection,cid:&str,source:&str)->Result<Vec<serde_json::Value>>{
    let mut events=crate::llm::simulation::tick(conn,cid,source).await?;
    crate::llm::consequences::tick(conn,cid,source).await?;
    let Some(t)=get_campaign_time_on(conn,cid).await? else{return Ok(events)};
    events.extend(super::routines::tick_on(conn,cid,source,t.elapsed_seconds).await?);
    let expired:Vec<(String,String)>=sqlx::query_as("UPDATE narrative_threads SET status='failed' WHERE campaign_id=? AND status='open' AND deadline_seconds IS NOT NULL AND deadline_seconds<=? RETURNING id,title")
        .bind(cid).bind(t.elapsed_seconds).fetch_all(&mut *conn).await?;
    for (id,title) in expired {
        let v=serde_json::json!({"thread_id":id,"title":title,"deadline_expired":true});
        sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'quest_deadline_expired',?)").bind(cid).bind(source).bind(v.to_string()).execute(&mut *conn).await?;
        events.push(v);
    }
    Ok(events)
}
pub async fn advance_and_tick_on(conn:&mut sqlx::SqliteConnection,cid:&str,source:&str,seconds:i64,reason:&str)->Result<(CampaignTime,Vec<serde_json::Value>)>{
    let time=advance_seconds_on(conn,cid,seconds,reason).await?;
    let events=tick_on(conn,cid,source).await?;
    sqlx::query("INSERT INTO campaign_events(campaign_id,turn_id,event_type,payload) VALUES(?,?,'clock_advanced',?)")
        .bind(cid).bind(source).bind(serde_json::json!({"seconds":seconds,"reason":reason,"elapsed_seconds":time.elapsed_seconds}).to_string()).execute(&mut *conn).await?;
    Ok((time,events))
}

#[cfg(test)] mod clock_tests {
    use super::*;
    #[test] fn boundaries(){
        assert_eq!(parts(86_399).day,1);
        assert_eq!(parts(86_400).day,2);
        assert_eq!(parts(90*DAY_SECONDS).season,"summer");
        assert_eq!(parts(89*DAY_SECONDS).season,"spring");
        assert_eq!(parts(360*DAY_SECONDS).season,"spring");
        assert_eq!(parts(28_800).period,"morning");
        assert_eq!(timestamp(2,480).unwrap(),115_200);
        assert!(timestamp(0,0).is_err());
    }
    #[test] fn walking(){
        assert_eq!(travel_seconds(4800,"normal").unwrap(),3600);
        assert_eq!(travel_seconds(4800,"difficult").unwrap(),7200);
        assert_eq!(travel_seconds(400,"normal").unwrap(),300);
        assert!(travel_seconds(0,"normal").is_err());
    }
}

// ─── Events ───────────────────────────────────────────────────────────────────

pub async fn create_event_table(
    pool: &SqlitePool,
    campaign_id: &str,
    name: &str,
    location_type: Option<&str>,
    trigger_type: &str,
    trigger_chance: i64,
) -> Result<EventTable> {
    let mut tx = pool.begin().await?;
    let value = create_event_table_on(&mut *tx, campaign_id, name, location_type, trigger_type, trigger_chance).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn create_event_table_on(
    pool: &mut sqlx::SqliteConnection,
    campaign_id: &str,
    name: &str,
    location_type: Option<&str>,
    trigger_type: &str,
    trigger_chance: i64,
) -> Result<EventTable> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO event_tables (id, campaign_id, name, location_type, trigger_type, trigger_chance)
         VALUES (?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(campaign_id)
    .bind(name)
    .bind(location_type)
    .bind(trigger_type)
    .bind(trigger_chance)
    .execute(&mut *pool)
    .await?;

    get_event_table_on(pool, &id).await?
        .ok_or_else(|| anyhow::anyhow!("Event table not found after creation"))
}

pub async fn get_event_table(pool: &SqlitePool, id: &str) -> Result<Option<EventTable>> {
    let mut tx = pool.begin().await?;
    let value = get_event_table_on(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn get_event_table_on(pool: &mut sqlx::SqliteConnection, id: &str) -> Result<Option<EventTable>> {
    Ok(sqlx::query_as::<_, EventTable>("SELECT * FROM event_tables WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *pool)
        .await?)
}

pub async fn add_event_entry(
    pool: &SqlitePool,
    table_id: &str,
    campaign_id: &str,
    data: &serde_json::Value,
) -> Result<EventEntry> {
    let mut tx = pool.begin().await?;
    let value = add_event_entry_on(&mut *tx, table_id, campaign_id, data).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn add_event_entry_on(
    pool: &mut sqlx::SqliteConnection,
    table_id: &str,
    campaign_id: &str,
    data: &serde_json::Value,
) -> Result<EventEntry> {
    let id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO event_entries (id, table_id, campaign_id, weight, event_type, title, description, conditions, is_repeatable)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&id)
    .bind(table_id)
    .bind(campaign_id)
    .bind(data["weight"].as_i64().unwrap_or(10))
    .bind(data["event_type"].as_str().unwrap_or("encounter"))
    .bind(data["title"].as_str().unwrap_or(""))
    .bind(data["description"].as_str().unwrap_or(""))
    .bind(data["conditions"].as_str())
    .bind(data["is_repeatable"].as_bool().unwrap_or(true))
    .execute(&mut *pool)
    .await?;

    get_event_entry_on(pool, &id).await?
        .ok_or_else(|| anyhow::anyhow!("Event entry not found after creation"))
}

pub async fn get_event_entry(pool: &SqlitePool, id: &str) -> Result<Option<EventEntry>> {
    let mut tx = pool.begin().await?;
    let value = get_event_entry_on(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn get_event_entry_on(pool: &mut sqlx::SqliteConnection, id: &str) -> Result<Option<EventEntry>> {
    Ok(sqlx::query_as::<_, EventEntry>("SELECT * FROM event_entries WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *pool)
        .await?)
}

/// Roll for a random event, weighted by entry weight
pub async fn roll_random_event(
    pool: &SqlitePool,
    campaign_id: &str,
    trigger_type: &str,
) -> Result<Option<EventEntry>> {
    use rand::Rng;

    // Get active table for this trigger type
    let table = sqlx::query_as::<_, EventTable>(
        "SELECT * FROM event_tables
         WHERE campaign_id = ? AND trigger_type = ? AND is_active = 1
         LIMIT 1"
    )
    .bind(campaign_id)
    .bind(trigger_type)
    .fetch_optional(pool)
    .await?;

    let table = match table {
        Some(t) => t,
        None => return Ok(None),
    };

    // Check trigger chance
    let roll: i64 = rand::thread_rng().gen_range(1..=100);
    if roll > table.trigger_chance {
        return Ok(None);
    }

    // Get eligible entries
    let entries = sqlx::query_as::<_, EventEntry>(
        "SELECT * FROM event_entries
         WHERE table_id = ?
           AND (is_repeatable = 1 OR times_triggered = 0)"
    )
    .bind(&table.id)
    .fetch_all(pool)
    .await?;

    if entries.is_empty() {
        return Ok(None);
    }

    // Weighted random selection
    let total_weight: i64 = entries.iter().map(|e| e.weight).sum();
    let mut roll = rand::thread_rng().gen_range(0..total_weight);

    for entry in &entries {
        roll -= entry.weight;
        if roll < 0 {
            // Mark as triggered
            sqlx::query(
                "UPDATE event_entries SET times_triggered = times_triggered + 1 WHERE id = ?"
            )
            .bind(&entry.id)
            .execute(pool)
            .await?;

            return Ok(Some(entry.clone()));
        }
    }

    Ok(entries.first().cloned())
}

pub async fn get_event_tables(
    pool: &SqlitePool,
    campaign_id: &str,
) -> Result<Vec<EventTable>> {
    let mut tx = pool.begin().await?;
    let value = get_event_tables_on(&mut *tx, campaign_id).await?;
    tx.commit().await?;
    Ok(value)
}

pub async fn get_event_tables_on(
    pool: &mut sqlx::SqliteConnection,
    campaign_id: &str,
) -> Result<Vec<EventTable>> {
    Ok(sqlx::query_as::<_, EventTable>(
        "SELECT * FROM event_tables WHERE campaign_id = ?"
    )
    .bind(campaign_id)
    .fetch_all(&mut *pool)
    .await?)
}