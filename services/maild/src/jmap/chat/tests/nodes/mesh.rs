// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
const C:&str="c@gamma.example.com";
const D:&str="d@beta.example.com";
async fn trio()->Result<(Node,Node,Node,tempfile::TempDir)>{
 let (mut ns,tmp)=fixture(true).await?;
 let mut c=ns.pop().unwrap();
 let mut b=ns.pop().unwrap();
 let mut a=ns.pop().unwrap();
 tokio::try_join!(a.broker_with("enforce",false),b.broker_with("enforce",false),c.broker_with("enforce",false))?;
 for n in [&a,&b,&c]{
   for peer in ["alpha","beta","gamma"]{
    if peer==n.name{continue}
    n.client().call("noded","noded.allow.grant",json!({"node":peer,"account":login(),"service":"maild","transport":"ws-d2","agent":"deny",
    "commands":["maild.peer.line","maild.peer.hello","maild.peer.person","maild.peer.withdraw","maild.peer.change","maild.peer.consent","maild.peer.group","maild.peer.list"],"seconds":3600})).await?;
   }
 }
 tokio::try_join!(a.start(""),b.start(""),c.start(""))?;
 tokio::try_join!(a.neighbours(json!(["beta","gamma"])),b.neighbours(json!(["alpha","gamma"])),c.neighbours(json!(["alpha","beta"])))?;
 for n in [&a,&b,&c]{until(async||Ok(n.db().query_row("SELECT count(*)=2 FROM chat_nodes WHERE outgoing AND incoming='timed'",[],|r|r.get::<_,bool>(0))?)).await?}
 Ok((a,b,c,tmp))
}
async fn until(mut test:impl AsyncFnMut()->Result<bool>)->Result<()>{
 let end=Instant::now()+Duration::from_secs(20);
 while !test().await?{
  anyhow::ensure!(Instant::now()<end,"condition timed out");
  sleep(Duration::from_millis(40)).await;
 }
 Ok(())
}
fn line(id:&Value,text:&str)->Value{json!({"id":id,"text":text,"lineId":Uuid::new_v4()})}
fn first()->Value{json!({"to":[B,C],"text":"start","lineId":Uuid::new_v4()})}
async fn count(n:&Node,who:&str,id:&Value,len:usize)->Result<()>{
 until(async||Ok(n.lines(who,id).await.ok().and_then(|v|v.as_array().map(Vec::len))==Some(len))).await
}
#[tokio::test(flavor="multi_thread")]
#[ignore="three loopback brokers"]
async fn rule_14_session_refused_before_counting()->Result<()>{
 let (mut a,b,_c,_tmp)=trio().await?;
 a.mail.stop();
 let peer=a.connect("maild").await?;
 let before=b.db().query_row("SELECT count(*) FROM chat_mesh_rate",[],|r|r.get::<_,i64>(0))?;
 for cmd in ["maild.peer.line","maild.peer.change"]{
    let v=peer.client().call("maild.beta",cmd,json!({"kind":"group","v":1,"for":Uuid::new_v4()})).await?;
    assert_eq!(v["error"],"session");
    let log=b.client().call("maild","maild.history",json!({})).await?;
    assert!(log["rows"].as_array().unwrap().iter().any(|r|r["action"]==cmd&&r["reason"]=="session"&&r["node"]=="alpha"));
 }
 assert_eq!(before,b.db().query_row("SELECT count(*) FROM chat_mesh_rate",[],|r|r.get::<_,i64>(0))?);
 assert_eq!(b.nodes().await?["listsWaiting"],0);
 Ok(())
}
#[tokio::test(flavor="multi_thread")]
#[ignore="three loopback brokers"]
async fn group_lines_and_change()->Result<()>{
 let (a,b,c,_tmp)=trio().await?;
 assert_eq!(a.api("a","Chat/lookup",json!({"to":[B,C]})).await?["available"],true);
 let sent=a.send("a",&first()).await?;
 println!("start {sent}");
 let id=&sent["chatId"];
 count(&b,"b",id,1).await?;
 count(&c,"c",id,1).await?;
 let mut change=line(id,"add");
 change["add"]=json!([D]);
 let made=b.send("b",&change).await?;
 println!("change {made}");
 count(&b,"d",id,1).await?;
 let say=c.send("c",&line(id,"hello")).await?;
 println!("line {say}");
 count(&a,"a",id,3).await?;
 count(&b,"b",id,3).await?;
 count(&b,"d",id,2).await?;
 assert_eq!(b.lines("d",id).await?[1]["text"],"hello");
 let get=b.api("d","Chat/get",json!({"ids":[id]})).await?;
 let group=&get["list"][0];
 assert_eq!(group["home"],"alpha","{get}");
 assert_eq!(group["members"].as_array().unwrap().len(),4);
 assert_eq!(group["revision"],2);
 until(async ||Ok(b.lines("d",id).await?[0]["text"]=="add")).await?;
 assert_eq!(a.lines("a",id).await?[1]["from"]["email"],B);
 Ok(())
}
