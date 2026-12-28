// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn key(node:&Node,address:&str)->String{
    let db=Connection::open(node.root.join("mail.db")).unwrap();
    let id:String=db.query_row("SELECT chat_key FROM accounts WHERE email=?1",[address],|r|r.get(0)).unwrap();
    full_key(&id,address)
}

async fn refused_call(client:&VerifiedConnection,to:&str,command:&str,args:Value,code:&str){
    let err=client.client().call(to,command,args).await.unwrap_err().to_string();
    assert_eq!(err,code,"{command} {to}");
}

const LINE:&str="maild.peer.line";
const HELLO:&str="maild.peer.hello";
const PERSON:&str="maild.peer.person";

#[tokio::test(flavor="multi_thread")]
#[ignore="two loopback brokers"]
async fn peer_checks()->Result<()> {
    let (mut a,b,_root)=pair().await?;
    let me=key(&a,A);
    let target=key(&b,B);
    let id=standing_id(&me,&target);
    let from=json!({"email":A,"key":me});
    let hello=json!({"v":1,"kind":"pair"});
    let time=datetime::Utc::now().timestamp_millis();
    let line=json!({"v":1,"kind":"pair","chat":id,"to":[target],"line":{
        "from":from,"text":"valid","topic":"","id":Uuid::new_v4(),"time":time}});
    let to="maild.beta";
    let first=a.send("a",&start(B,"standing")).await?;
    assert_eq!(first["chatId"],id);
    assert_eq!(first["state"],"delivered");
    let files=json!({"id":id,"text":"file","lineId":Uuid::new_v4(),"files":[{}]});
    let refusal=a.api("a","Email/set",json!({"create":{"one":{(PROPERTY):files}}})).await?;
    assert_eq!(refusal["notCreated"]["one"]["reason"]["code"],"remoteFiles");
    assert_eq!(a.lines("a",&first["chatId"]).await?.as_array().unwrap().len(),1);
    a.mail.stop();
    let client=a.connect("maild").await?;
    refused_call(b.admin.as_ref().unwrap(),"maild",HELLO,hello.clone(),"remoteOnly").await;
    refused_call(a.admin.as_ref().unwrap(),to,HELLO,hello.clone(),"service").await;
    refused_call(&client,to,"maild.peer.withdraw",hello.clone(),"update").await;
    for (path,value,code) in [
        ("/v",json!(2),"update"),
        ("/kind",json!("group"),"update"),
        ("/line/from/email",json!("c@alpha.example.com"),"sender"),
        ("/line/from/key",json!(key(&b,B)),"sender"),
        ("/chat",json!(standing_id(&me,&key(&b,"c@beta.example.com"))),"chat"),
        ("/chat",json!(Uuid::new_v4()),"chat"),
        ("/line/text",json!("x".repeat(MAX_TEXT_BYTES+1)),"text"),
        ("/line/text",json!(""),"text"),
        ("/line/id",json!("invalid"),"invalid"),
        ("/to",json!([target,target]),"target"),
        ("/to",json!([me]),"target"),
    ] {
        let mut bad=line.clone();
        *bad.pointer_mut(path).unwrap()=value;
        refused_call(&client,to,LINE,bad,code).await;
    }
    let mut files=line.clone();
    files["line"]["files"]=json!([{}]);
    refused_call(&client,to,LINE,files,"remoteFiles").await;
    let mut other=line.clone();
    other["line"]["from"]=json!({"key":target,"email":B});
    refused_call(&client,to,LINE,other,"sender").await;
    let mut topic=line.clone();
    topic["chat"]=json!(Uuid::new_v4());
    topic["line"]["topic"]=json!("x".repeat(201));
    refused_call(&client,to,LINE,topic,"topic").await;
    let mut future=line;
    future["line"]["time"]=json!(time+86400000);
    let answer=client.client().call(to,LINE,future.clone()).await?;
    assert_eq!(answer["to"][0]["state"],"filed");
    assert_eq!(client.client().call(to,LINE,future).await?,answer);
    let lines=b.lines("b",&first["chatId"]).await?;
    assert_eq!(lines.as_array().unwrap().len(),2);
    assert!(lines[1]["at"].as_str().unwrap() < crate::mailstore::chat::utc_date(time+86400000).unwrap().as_str());
    b.neighbours(json!([])).await?;
    refused_call(&client,to,HELLO,hello.clone(),"notNeighbour").await;
    b.neighbours(json!(["gamma"])).await?;
    refused_call(&client,to,HELLO,hello.clone(),"notNeighbour").await;
    refused_call(&client,to,HELLO,json!({"v":1,"kind":"pair","node":"gamma"}),"notNeighbour").await;
    b.neighbours(json!(["alpha"])).await?;
    assert_eq!(client.client().call(to,HELLO,hello).await?["allowed"],true);
    Ok(())
}

#[tokio::test(flavor="multi_thread")]
#[ignore="two loopback brokers"]
async fn person_denials_match()->Result<()> {
    let (mut a,b,_root)=pair().await?;
    let me=key(&a,A);
    a.mail.stop();
    let client=a.connect("maild").await?;
    Connection::open(b.root.join("mail.db"))?.execute("UPDATE accounts SET password='!' WHERE email=?1",[B])?;
    let mut samples=[Vec::new(),Vec::new()];
    for i in 0..40 {
        let which=i%2;
        let address=[B,"x@beta.example.com"][which];
        let body=json!({"v":1,"kind":"pair","from":{"key":me,"email":A},"address":address});
        let start=Instant::now();
        refused_call(&client,"maild.beta",PERSON,body,"unavailable").await;
        samples[which].push(start.elapsed().as_micros());
    }
    for set in &mut samples {set.sort();assert!(set[0]>=20_000);}
    println!("denied person medians (us) {} {}",samples[0][10],samples[1][10]);
    assert!(samples[0][10].abs_diff(samples[1][10])<5_000);
    Ok(())
}
