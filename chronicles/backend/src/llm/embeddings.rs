//! Optional OpenAI-compatible embedding retrieval. Lexical retrieval remains available offline.
use anyhow::{bail, Context, Result};
use serde_json::{json,Value};
use sqlx::SqlitePool;
use std::time::Duration;
#[derive(Clone)]
pub struct Embeddings { endpoint:String, model:String, key:String, client:reqwest::Client }
impl Embeddings {
    pub fn configured()->Option<Self>{
        let endpoint=std::env::var("LLM_EMBEDDING_ENDPOINT").ok()?;
        let model=std::env::var("LLM_EMBEDDING_MODEL").ok()?;
        if endpoint.trim().is_empty()||model.trim().is_empty(){return None}
        Some(Self{endpoint,model,key:std::env::var("LLM_EMBEDDING_API_KEY").unwrap_or_default(),client:reqwest::Client::builder().timeout(Duration::from_secs(12)).build().ok()?})
    }
    fn model_key(&self)->String{format!("{}:{}",self.endpoint,self.model)}
    async fn encode(&self,inputs:&[String])->Result<Vec<Vec<f32>>>{
        if inputs.is_empty(){return Ok(vec![])}
        let mut req=self.client.post(&self.endpoint).json(&json!({"model":self.model,"input":inputs}));
        if !self.key.is_empty(){req=req.bearer_auth(&self.key)}
        let response=req.send().await?;
        if !response.status().is_success(){bail!("Embedding provider HTTP {}",response.status())}
        let body:Value=response.json().await?;
        let data=body["data"].as_array().context("Missing embedding data")?;
        let mut out=vec![vec![];inputs.len()];
        for item in data{
            let i=item["index"].as_u64().context("Missing embedding index")? as usize;
            if i>=out.len()||!out[i].is_empty(){bail!("Invalid embedding index")}
            let vector:Vec<f32>=serde_json::from_value(item["embedding"].clone())?;
            if vector.is_empty()||vector.len()>8192||vector.iter().any(|v|!v.is_finite()){bail!("Invalid embedding vector")}
            out[i]=vector;
        }
        if out.iter().any(Vec::is_empty){bail!("Missing embeddings")}
        Ok(out)
    }
    pub async fn index(&self,pool:&SqlitePool,cid:&str)->Result<()>{
        let key=self.model_key();
        let rows:Vec<(i64,String)>=sqlx::query_as("SELECT e.id,e.payload FROM campaign_events e LEFT JOIN event_embeddings v ON v.event_id=e.id AND v.model_key=? WHERE e.campaign_id=? AND v.event_id IS NULL ORDER BY e.id ASC LIMIT 32").bind(&key).bind(cid).fetch_all(pool).await?;
        if rows.is_empty(){return Ok(())}
        let inputs=rows.iter().map(|(_,p)|super::memory::cap(p,4000)).collect::<Vec<_>>();
        let vectors=self.encode(&inputs).await?;
        let mut tx=pool.begin().await?;
        for ((id,_),vec) in rows.into_iter().zip(vectors){
            sqlx::query("INSERT OR IGNORE INTO event_embeddings(event_id,model_key,vector) SELECT id,?,? FROM campaign_events WHERE id=? AND campaign_id=?").bind(&key).bind(serde_json::to_string(&vec)?).bind(id).bind(cid).execute(&mut *tx).await?;
        }
        tx.commit().await?;Ok(())
    }
    pub async fn search(&self,pool:&SqlitePool,cid:&str,input:&str)->Result<Vec<String>>{
        if input.trim().is_empty(){return Ok(vec![])}
        let query=self.encode(&[super::memory::cap(input,4000)]).await?.pop().context("Missing question embedding")?;
        let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT e.id,e.payload,v.vector FROM event_embeddings v JOIN campaign_events e ON e.id=v.event_id WHERE e.campaign_id=? AND v.model_key=? ORDER BY e.id DESC LIMIT 5000").bind(cid).bind(self.model_key()).fetch_all(pool).await?;
        let mut scored=vec![];
        for (id,payload,vector) in rows{
            if let Ok(vector)=serde_json::from_str::<Vec<f32>>(&vector){
                if let Some(score)=cosine(&query,&vector){scored.push((score,id,payload));}
            }
        }
        scored.sort_by(|a,b|b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
        Ok(scored.into_iter().filter(|s|s.0>0.15).take(8).map(|s|s.2).collect())
    }
}
fn cosine(a:&[f32],b:&[f32])->Option<f32>{
    if a.len()!=b.len()||a.is_empty(){return None}
    let(mut dot,mut aa,mut bb)=(0f64,0f64,0f64);
    for (&x,&y) in a.iter().zip(b){let(x,y)=(x as f64,y as f64);dot+=x*y;aa+=x*x;bb+=y*y;}
    if aa==0.||bb==0.{return None}
    let score=(dot/(aa*bb).sqrt()) as f32;score.is_finite().then_some(score)
}
#[cfg(test)]
mod tests{use super::*;#[test]fn similarity(){assert_eq!(cosine(&[1.,0.],&[1.,0.]),Some(1.));assert_eq!(cosine(&[1.,0.],&[0.,1.]),Some(0.));assert_eq!(cosine(&[0.],&[1.]),None);assert_eq!(cosine(&[1.],&[1.,0.]),None);}}
