//! Persistent tactical overlay. The existing combat engine owns HP and initiative.
use anyhow::{Context,Result,ensure};
use serde::{Deserialize,Serialize};
use serde_json::{json,Value};
use sqlx::{SqliteConnection,SqlitePool};
use std::collections::{BinaryHeap,HashMap,HashSet};
use std::cmp::Reverse;

#[derive(Debug,Clone,Copy,Deserialize,Serialize,PartialEq,Eq,Hash,PartialOrd,Ord)]
pub struct Point{pub x:i64,pub y:i64}
#[derive(Debug,Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tile{pub x:i64,pub y:i64,pub kind:String}
#[derive(Debug,Clone,Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout{width:i64,height:i64,#[serde(default)]tiles:Vec<Tile>}
#[derive(Debug,Clone,Serialize,sqlx::FromRow)]
pub struct Token{pub actor_id:String,pub name:String,pub side:String,pub x:i64,pub y:i64,pub speed_feet:i64,pub movement_left:i64,pub reach_feet:i64,pub size:i64}
impl Token{fn point(&self)->Point{Point{x:self.x,y:self.y}}}
#[derive(Debug,Serialize)]
pub struct Board{pub width:i64,pub height:i64,pub tiles:Vec<Tile>,pub tokens:Vec<Token>}
impl Board{
 fn inside(&self,p:Point)->bool{p.x>=0&&p.y>=0&&p.x<self.width&&p.y<self.height}
 fn kind(&self,p:Point)->&str{self.tiles.iter().find(|t|t.x==p.x&&t.y==p.y).map(|t|t.kind.as_str()).unwrap_or("floor")}
 fn fits(&self,p:Point,size:i64,actor:&str)->bool{
   footprint(p,size).all(|q|self.inside(q)&&self.kind(q)!="wall"&&!self.tokens.iter().any(|t|t.actor_id!=actor&&footprint(t.point(),t.size).any(|r|r==q)))
 }
 fn token(&self,id:&str)->Result<&Token>{self.tokens.iter().find(|t|t.actor_id==id).context("Combatant has no battlefield position")}
 fn cost(&self,p:Point,size:i64)->i64{if footprint(p,size).any(|q|self.kind(q)=="difficult"){10}else{5}}
}
fn footprint(p:Point,size:i64)->impl Iterator<Item=Point>{(0..size).flat_map(move|dy|(0..size).map(move|dx|Point{x:p.x+dx,y:p.y+dy}))}
fn distance(p:Point,ps:i64,q:Point,qs:i64)->i64{
 footprint(p,ps).flat_map(|a|footprint(q,qs).map(move|b|(a.x-b.x).abs().max((a.y-b.y).abs())*5)).min().unwrap_or(0)
}
fn line_clear(b:&Board,from:Point,to:Point)->bool{
 let(mut x,mut y)=(from.x,from.y);let dx=(to.x-x).abs();let dy=-(to.y-y).abs();let sx=if x<to.x{1}else{-1};let sy=if y<to.y{1}else{-1};let mut err=dx+dy;
 loop{
   if x==to.x&&y==to.y{return true}
   let old=Point{x,y};let twice=2*err;if twice>=dy{err+=dy;x+=sx}if twice<=dx{err+=dx;y+=sy}
   if b.kind(Point{x,y})=="wall"{return false}
   if old.x!=x&&old.y!=y&&b.kind(Point{x:old.x,y})=="wall"&&b.kind(Point{x,y:old.y})=="wall"{return false}
 }
}
fn can_reach(b:&Board,p:Point,ps:i64,target:&Token,range:i64)->bool{
 distance(p,ps,target.point(),target.size)<=range&&footprint(p,ps).any(|a|footprint(target.point(),target.size).any(|z|line_clear(b,a,z)))
}
/// Dijkstra with fixed five-foot diagonal rule, no corner cutting, terrain costs,
/// and every occupied tile in the creature footprint considered.
fn paths(b:&Board,t:&Token,budget:i64)->(HashMap<Point,i64>,HashMap<Point,Point>){
 let start=t.point();let mut cost=HashMap::from([(start,0)]);let mut prev=HashMap::new();let mut queue=BinaryHeap::from([Reverse((0,start))]);
 while let Some(Reverse((n,p)))=queue.pop(){if cost.get(&p)!=Some(&n){continue}
   for dy in -1..=1{for dx in -1..=1{if dx==0&&dy==0{continue}let q=Point{x:p.x+dx,y:p.y+dy};
     if !b.fits(q,t.size,&t.actor_id){continue}
     if dx!=0&&dy!=0&&(!b.fits(Point{x:p.x+dx,y:p.y},t.size,&t.actor_id)||!b.fits(Point{x:p.x,y:p.y+dy},t.size,&t.actor_id)){continue}
     let next=n+b.cost(q,t.size);if next<=budget&&cost.get(&q).map_or(true,|v|next<*v){cost.insert(q,next);prev.insert(q,p);queue.push(Reverse((next,q)))}
   }}
 }
 (cost,prev)
}
fn route(prev:&HashMap<Point,Point>,start:Point,end:Point)->Vec<Point>{let mut p=end;let mut r=vec![p];while p!=start{let Some(q)=prev.get(&p)else{break};p=*q;r.push(p)}r.reverse();r}
pub async fn load_on(conn:&mut SqliteConnection,enc:&str)->Result<Option<Board>>{
 let row:Option<(i64,i64,String)>=sqlx::query_as("SELECT width,height,tiles_json FROM battlefields WHERE encounter_id=?").bind(enc).fetch_optional(&mut *conn).await?;
 let Some((width,height,raw))=row else{return Ok(None)};
 // Exclude defeated enemies/companions from occupancy. Player remains on map when downed.
 let tokens=sqlx::query_as::<_,Token>("SELECT t.actor_id,t.name,t.side,t.x,t.y,t.speed_feet,t.movement_left,t.reach_feet,t.size FROM battle_tokens t WHERE t.encounter_id=? AND (t.side='player' OR EXISTS(SELECT 1 FROM combat_enemies e WHERE e.id=t.actor_id AND e.encounter_id=t.encounter_id AND e.is_alive=1) OR EXISTS(SELECT 1 FROM companions c WHERE c.id=t.actor_id AND c.is_active=1 AND c.is_alive=1 AND c.current_hp>0)) ORDER BY t.actor_id").bind(enc).fetch_all(&mut *conn).await?;
 Ok(Some(Board{width,height,tiles:serde_json::from_str(&raw)?,tokens}))
}
pub async fn load(pool:&SqlitePool,enc:&str)->Result<Option<Board>>{let mut c=pool.acquire().await?;load_on(&mut *c,enc).await}
pub async fn create_on(conn:&mut SqliteConnection,cid:&str,enc:&str,player:&crate::models::Player,participants:&[super::combat::TurnParticipant],enemies:&[Value],allies:&[Value],layout:Option<&Value>)->Result<()>{
 ensure!(participants.len()<=30,"Too many tactical combatants");
 let l:Layout=if let Some(v)=layout{serde_json::from_value(v.clone())?}else{Layout{width:12,height:10,tiles:vec![]}};
 ensure!((6..=30).contains(&l.width)&&(6..=30).contains(&l.height),"Invalid battlefield dimensions");
 let mut seen=HashSet::new();for t in &l.tiles{ensure!(t.x>=0&&t.y>=0&&t.x<l.width&&t.y<l.height&&matches!(t.kind.as_str(),"wall"|"difficult"|"cover")&&seen.insert((t.x,t.y)),"Invalid or duplicate terrain tile")}
 let mut b=Board{width:l.width,height:l.height,tiles:l.tiles,tokens:vec![]};
 sqlx::query("INSERT INTO battlefields(encounter_id,campaign_id,width,height,tiles_json) VALUES(?,?,?,?,?)").bind(enc).bind(cid).bind(b.width).bind(b.height).bind(serde_json::to_string(&b.tiles)?).execute(&mut *conn).await?;
 let mut specs=vec![(player.id.clone(),player.name.clone(),"player".to_string(),30,5,1)];
 let(mut ei,mut ai)=(0,0);
 for p in participants{let data=match p.participant_type.as_str(){"enemy"=>{let v=enemies.get(ei);ei+=1;v},"ally"=>{let v=allies.get(ai);ai+=1;v},_=>None};
 let speed=data.and_then(|v|v["speed_feet"].as_i64()).unwrap_or(30);
 let default_range=if data.and_then(|v|v["enemy_type"].as_str())==Some("humanoid_ranged"){60}else{5};
 let reach=data.and_then(|v|v["reach_feet"].as_i64()).unwrap_or(default_range);
 let size=data.and_then(|v|v["size"].as_i64()).unwrap_or(1);
 ensure!((0..=60).contains(&speed)&&speed%5==0&&(5..=600).contains(&reach)&&(1..=2).contains(&size),"Invalid combatant movement, reach or size");
 if p.is_alive{specs.push((p.id.clone(),p.name.clone(),if p.participant_type=="enemy"{"enemy".into()}else{"ally".into()},speed,reach,size))}
 }
 for(id,name,side,speed,reach,size)in specs{
   let right=side=="enemy";let mut points:Vec<Point>=(0..b.height).flat_map(|y|(0..b.width).map(move|x|Point{x,y})).collect();
   points.sort_by_key(|p|(if right{(b.width-2-p.x).abs()}else{(p.x-1).abs()},(p.y-b.height/2).abs(),p.y,p.x));
   let p=points.into_iter().find(|p|b.fits(*p,size,&id)).context("Battlefield has insufficient free space")?;
   sqlx::query("INSERT INTO battle_tokens(encounter_id,actor_id,name,side,x,y,speed_feet,movement_left,reach_feet,size) VALUES(?,?,?,?,?,?,?,?,?,?)").bind(enc).bind(&id).bind(&name).bind(&side).bind(p.x).bind(p.y).bind(speed).bind(speed).bind(reach).bind(size).execute(&mut *conn).await?;
   b.tokens.push(Token{actor_id:id,name,side,x:p.x,y:p.y,speed_feet:speed,movement_left:speed,reach_feet:reach,size});
 }
 Ok(())
}
pub fn current_actor(enc:&super::combat::CombatEncounter,id:&str)->Result<()>{
 let order:Vec<super::combat::TurnParticipant>=serde_json::from_str(enc.turn_order_json.as_deref().unwrap_or("[]"))?;
 ensure!(enc.player_rolled_initiative&&order.get(enc.turn_index as usize).is_some_and(|p|p.id==id),"Not this combatant's turn");Ok(())
}
pub async fn reset(pool:&SqlitePool,enc:&str,actor:&str)->Result<()>{
 sqlx::query("UPDATE battle_tokens SET movement_left=speed_feet WHERE encounter_id=? AND actor_id=?").bind(enc).bind(actor).execute(pool).await?;Ok(())
}
pub async fn move_player(pool:&SqlitePool,cid:&str,player:&crate::models::Player,dest:Point)->Result<Value>{
 let mut tx=pool.begin().await?;let enc=super::combat::get_active_encounter_on(&mut *tx,cid).await?.context("No active encounter")?;
 current_actor(&enc,&player.id)?;ensure!(player.current_hp>0,"Player cannot move while downed");
 let b=load_on(&mut *tx,&enc.id).await?.context("Abstract combat has no grid")?;let t=b.token(&player.id)?;
 let (cost,prev)=paths(&b,t,t.movement_left);let spent=*cost.get(&dest).context("Destination blocked or outside remaining movement")?;
 let n=sqlx::query("UPDATE battle_tokens SET x=?,y=?,movement_left=movement_left-? WHERE encounter_id=? AND actor_id=? AND x=? AND y=? AND movement_left=?").bind(dest.x).bind(dest.y).bind(spent).bind(&enc.id).bind(&player.id).bind(t.x).bind(t.y).bind(t.movement_left).execute(&mut *tx).await?.rows_affected();
 ensure!(n==1,"Movement changed concurrently");let path=route(&prev,t.point(),dest);tx.commit().await?;Ok(json!({"path":path,"spent_feet":spent,"movement_left":t.movement_left-spent}))
}
pub async fn dash(pool:&SqlitePool,cid:&str,player:&crate::models::Player)->Result<Value>{
 let mut tx=pool.begin().await?;let enc=super::combat::get_active_encounter_on(&mut *tx,cid).await?.context("No active encounter")?;current_actor(&enc,&player.id)?;
 let b=load_on(&mut *tx,&enc.id).await?.context("Abstract combat has no grid")?;let t=b.token(&player.id)?;
 ensure!(player.current_hp>0&&enc.attacks_made_this_action==0&&enc.actions_remaining>0&&t.movement_left+t.speed_feet<=120,"No action available to Dash");
 let n=sqlx::query("UPDATE combat_encounters SET actions_remaining=actions_remaining-1,attacks_made_this_action=99 WHERE id=? AND actions_remaining>0 AND attacks_made_this_action=0").bind(&enc.id).execute(&mut *tx).await?.rows_affected();ensure!(n==1,"Action unavailable");
 sqlx::query("UPDATE battle_tokens SET movement_left=movement_left+? WHERE encounter_id=? AND actor_id=?").bind(t.speed_feet).bind(&enc.id).bind(&player.id).execute(&mut *tx).await?;
 tx.commit().await?;Ok(json!({"movement_left":t.movement_left+t.speed_feet}))
}
/// Weapon range inferred from existing item metadata; explicit spell ranges use
/// the spell record. Returns range, normal range (for long-range disadvantage).
pub async fn player_range(pool:&SqlitePool,player:&crate::models::Player,spell:Option<&str>)->Result<(i64,i64)>{
 if let Some(id)=spell{let known:i64=sqlx::query_scalar("SELECT COUNT(*) FROM known_spells WHERE player_id=? AND spell_id=?").bind(&player.id).bind(id).fetch_one(pool).await?;ensure!(known>0,"Spell is not known by player");let s=super::spells::get_spell(pool,id).await?.context("Unknown spell")?;let r=s["range_feet"].as_i64().or(s["area_size_feet"].as_i64()).unwrap_or(5).max(5);return Ok((r,r))}
 let row:Option<(Option<String>,Option<String>,String)>=sqlx::query_as("SELECT weapon_range,weapon_type,name FROM items WHERE owner_id=? AND owner_type='player' AND is_equipped=1 AND item_type='weapon' AND slot IN ('main_hand','off_hand') ORDER BY CASE slot WHEN 'main_hand' THEN 0 ELSE 1 END LIMIT 1").bind(&player.id).fetch_optional(pool).await?;
 let Some((kind,typ,name))=row else{return Ok((5,5))};let w=typ.unwrap_or(name).to_lowercase().replace([' ','-'],"_");
 if kind.as_deref()==Some("ranged")||w.contains("bow")||w=="sling"||w=="dart"{
   let (n,m)=if w.contains("longbow"){(150,600)}else if w.contains("heavy_crossbow"){(100,400)}else if w.contains("hand_crossbow"){(30,120)}else if w.contains("bow"){(80,320)}else{(30,120)};Ok((m,n))
 }else if ["glaive","halberd","pike","whip","lance"].contains(&w.as_str()){Ok((10,10))}else{Ok((5,5))}
}
pub async fn validate_target(pool:&SqlitePool,enc:&str,actor:&str,target:&str,range:i64)->Result<(i64,i64)>{
 let Some(b)=load(pool,enc).await? else{return Ok((0,0))};
 let a=b.token(actor)?;let t=b.token(target)?;
 ensure!(can_reach(&b,a.point(),a.size,t,range),"Target is out of range or blocked by terrain");
 let d=distance(a.point(),a.size,t.point(),t.size);
 let cover=if range>10&&footprint(t.point(),t.size).any(|p|b.kind(p)=="cover"){2}else{0};Ok((d,cover))
}
/// Choose a complete shortest route to an available attack tile, then
/// stop at the furthest step affordable this turn. Searching only one turn
/// ahead can strand actors at walls when the necessary detour leads away
/// from their target. If no attack tile is connected, approach as far as
/// possible toward the nearest connected tile instead.
fn plan_approach(b:&Board,a:&Token,t:&Token,r:i64)->Result<(Point,i64,bool)>{
 let (cost,prev)=paths(b,a,b.width*b.height*10);
 let mut candidates:Vec<(Point,i64)>=cost.iter().map(|(p,c)|(*p,*c)).collect();
 candidates.sort_by_key(|(p,c)|{let valid=can_reach(b,*p,a.size,t,r);let d=distance(*p,a.size,t.point(),t.size);(!valid,if valid{*c}else{d},*c,*p)});
 let (goal,_)=candidates.first().copied().context("No legal movement")?;
 let p=route(&prev,a.point(),goal).into_iter().take_while(|p|cost[p]<=a.speed_feet).last().unwrap_or(a.point());
 Ok((p,cost[&p],can_reach(b,p,a.size,t,r)))
}
pub async fn approach(pool:&SqlitePool,enc:&str,actor:&str,target:&str,override_range:Option<i64>)->Result<(bool,i64)>{
 let mut tx=pool.begin().await?;let Some(b)=load_on(&mut *tx,enc).await?else{return Ok((true,0))};
 let a=b.token(actor)?;let t=b.token(target)?;let r=override_range.unwrap_or(a.reach_feet);
 let (p,spent,valid)=plan_approach(&b,a,t,r)?;
 sqlx::query("UPDATE battle_tokens SET x=?,y=?,movement_left=? WHERE encounter_id=? AND actor_id=?").bind(p.x).bind(p.y).bind(a.speed_feet-spent).bind(enc).bind(actor).execute(&mut *tx).await?;
 tx.commit().await?;Ok((valid,spent))
}
pub async fn state(pool:&SqlitePool,enc:&str,player:&crate::models::Player)->Result<Value>{
 let Some(b)=load(pool,enc).await?else{return Ok(Value::Null)};let t=b.token(&player.id)?;let (cost,_)=paths(&b,t,t.movement_left);
 let mut reachable:Vec<_>=cost.into_iter().map(|(p,c)|json!({"x":p.x,"y":p.y,"cost":c})).collect();reachable.sort_by_key(|p|(p["y"].as_i64(),p["x"].as_i64()));
 let (range,_)=player_range(pool,player,None).await?;
 let targets:Vec<_>=b.tokens.iter().filter(|q|q.side=="enemy").map(|q|json!({"id":q.actor_id,"distance":distance(t.point(),t.size,q.point(),q.size),"in_range":can_reach(&b,t.point(),t.size,q,range),"line_of_sight":can_reach(&b,t.point(),t.size,q,3000)})).collect();
 Ok(json!({"board":b,"reachable":reachable,"targets":targets,"tile_feet":5,"weapon_range":range}))
}

#[cfg(test)]mod tests{
 use super::*;
 fn tok(id:&str,x:i64,y:i64)->Token{Token{actor_id:id.into(),name:id.into(),side:"player".into(),x,y,speed_feet:30,movement_left:30,reach_feet:5,size:1}}
 #[test]fn path_blocks_corners_and_counts_terrain(){let a=tok("a",0,0);let b=Board{width:6,height:6,tiles:vec![Tile{x:1,y:0,kind:"wall".into()},Tile{x:0,y:1,kind:"difficult".into()}],tokens:vec![a.clone(),tok("other",1,2)]};let(c,_)=paths(&b,&a,15);assert_eq!(c.get(&Point{x:0,y:1}),Some(&10));assert_eq!(c.get(&Point{x:1,y:1}),Some(&15));assert!(!c.contains_key(&Point{x:1,y:2}));assert!(!c.contains_key(&Point{x:1,y:0}));}
 #[test]fn range_and_walls(){let a=tok("a",0,0);let t=tok("target",2,0);let mut b=Board{width:6,height:6,tiles:vec![Tile{x:1,y:0,kind:"wall".into()}],tokens:vec![a.clone(),t.clone()]};assert!(!can_reach(&b,a.point(),1,&t,30));b.tiles.clear();assert!(!can_reach(&b,a.point(),1,&t,5));assert!(can_reach(&b,a.point(),1,&t,10));}
 #[test]fn auto_actor_plans_detour_beyond_one_turn(){let mut a=tok("a",2,1);a.speed_feet=10;let t=tok("target",4,1);let mut b=Board{width:8,height:8,tiles:(0..6).map(|y|Tile{x:3,y,kind:"wall".into()}).collect(),tokens:vec![a.clone(),t.clone()]};let (p,spent,valid)=plan_approach(&b,&a,&t,5).unwrap();assert!(p.y>1);assert_eq!(spent,10);assert!(!valid);for _ in 0..12{let (p,_,valid)=plan_approach(&b,&a,&t,5).unwrap();a.x=p.x;a.y=p.y;b.tokens[0]=a.clone();if valid{return}}panic!("Actor failed to navigate wall");}
}
