use crate::{
    Hook,
    store::{self, Outcome},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::process::Stdio;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::{
    io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

pub fn hook(action: Hook) -> Result<Value> {
    if matches!(action, Hook::Config) {
        return Ok(
            json!({"consortium":{"SessionStart":[{"type":"command","command":"cstm hook start"}],"Stop":[{"type":"command","command":"cstm hook stop"}]}}),
        );
    }
    let payload: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let id = payload["conversationId"]
        .as_str()
        .or_else(|| payload["session_id"].as_str())
        .context("missing session ID")?;
    ensure!(
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)),
        "invalid session ID"
    );
    let sid = format!("agy:{id}");
    if matches!(action, Hook::Start) {
        return Ok(
            json!({"injectSteps":[{"systemMessage":{"systemMessage":format!("For Consortium commands in this session use cstm --session {sid}.")}}]}),
        );
    }
    if payload["continuationActive"] == true || payload["continuation_active"] == true {
        return Ok(json!({}));
    }
    let mut db = store::open()?;
    if let Some(job) = store::claim(&mut db, "agy", Some(&sid))? {
        // The hook protocol has no receipt. Never re-send a returned continuation automatically.
        store::finish(&db, job.id, Outcome::Unknown)?;
        return Ok(json!({"decision":"continue","reason":job.text}));
    }
    Ok(json!({}))
}

async fn line(out: &mut (impl AsyncWriteExt + Unpin), s: &str) -> Result<()> {
    out.write_all(s.as_bytes()).await?;
    out.write_all(b"\n").await?;
    out.flush().await?;
    Ok(())
}

// Preserve editor requests, notifications and user permission decisions verbatim.
// Only sessions opened through this transport may receive injected prompts.
pub async fn bridge() -> Result<()> {
    let mut db = store::open()?;
    let mut child = Command::new("agy")
        .arg("acp")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut agent = child.stdin.take().unwrap();
    let mut responses = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut requests = BufReader::new(io::stdin()).lines();
    let mut editor = io::stdout();
    let mut sessions = HashSet::<String>::new();
    let mut opening = HashMap::new();
    let mut outstanding = HashMap::<String, (i64, String)>::new();
    let mut timer = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            req=requests.next_line()=>{
                let Some(s)=req? else{break};
                let v:Value=serde_json::from_str(&s)?;
                let sid=v["params"]["sessionId"].as_str();
                match v["method"].as_str(){
                    Some("session/new"|"session/load"|"session/resume"|"session/fork")=>{
                        opening.insert(v["id"].to_string(),sid.map(str::to_owned));
                    }
                    Some("session/close")=>{if let Some(id)=sid{sessions.remove(id);}}
                    _=>()
                }
                line(&mut agent,&s).await?;
            }
            resp=responses.next_line()=>{
                let Some(s)=resp? else{break};
                let v:Value=serde_json::from_str(&s)?;
                if v.get("method").is_none(){
                    if let Some((job,_))=v["id"].as_str().and_then(|k|outstanding.remove(k)){
                        let outcome=if v.get("error").is_some(){Outcome::Retry}else if v.get("result").is_some(){Outcome::Submitted}else{Outcome::Unknown};
                        store::finish(&db,job,outcome)?;
                        continue
                    }
                    if let Some(fallback)=opening.remove(&v["id"].to_string())
                        && v.get("result").is_some()
                        && let Some(sid)=v["result"]["sessionId"].as_str().map(str::to_owned).or(fallback){
                        sessions.insert(sid);
                    }
                }
                line(&mut editor,&s).await?;
            }
            _=timer.tick()=>{
                for sid in &sessions{
                    if outstanding.values().any(|(_,id)|id==sid){continue}
                    if let Some(job)=store::claim(&mut db,"agy",Some(&format!("agy:{sid}")))?{
                        let id=format!("cstm-{}-{}",std::process::id(),job.id);
                        let msg=json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":job.text}]}});
                        line(&mut agent,&msg.to_string()).await?;
                        outstanding.insert(id,(job.id,sid.clone()));
                    }
                }
            }
        }
    }
    for (id, _) in outstanding.values() {
        store::finish(&db, *id, Outcome::Unknown)?;
    }
    drop(agent);
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        child.kill().await?;
    }
    Ok(())
}
