// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[tokio::test(flavor="multi_thread")]
#[ignore="three loopback brokers"]
async fn six_people_sixty_line_ids_and_cost_of_one_hundred()->Result<()>{

 let (a,b,c,_tmp)=trio().await?;
 let mut v=first();
 v["to"]=json!([B,C,D,"c@beta.example.com","d@gamma.example.com"]);
 let id=a.send("a",&v).await?["chatId"].clone();
 let readers=[(&a,"a"),(&b,"b"),(&b,"d"),(&b,"c"),(&c,"c"),(&c,"d")];
 for (n,w) in readers{count(n,w,&id,1).await?}
 until(async||Ok(a.lines("a",&id).await?[0]["state"]=="delivered")).await?;
 for n in [&a,&b,&c]{trace(n)?}
 let started=Instant::now();
 let mut times=vec![];
 for i in 1..=100{
    let (n,w)=if i<=60{(&b,"b")}else{(&c,"c")};
    let begin=Instant::now();
    let sent=n.send(w,&line(&id,&format!("message {i}"))).await?;
    if sent["state"]=="waiting"{until(async||Ok(n.lines(w,&id).await?[i]["state"]=="delivered")).await?}
    else{assert_eq!(sent["state"],"delivered","{sent}")}
    times.push(begin.elapsed().as_micros());
    if i==60{assert!(started.elapsed()<Duration::from_secs(60))}
 }
 times.sort();
 println!("five copies over three nodes, 100 lines, median {} us, p95 {} us",times[49],times[94]);
 for (n,w) in readers{
    let lines=n.lines(w,&id).await?;
    assert_eq!(lines.as_array().unwrap().len(),101,"{w} {}",n.name);
    for i in 1..=100{assert_eq!(lines[i]["text"],format!("message {i}"))}
 }
 for (n,expected) in [(&a,0),(&b,180),(&c,160)]{
    assert_eq!(calls(n,LINE),expected,"{}",n.name);
    assert_eq!(calls(n,""),expected,"{}",n.name);
 }
 let started=Instant::now();
 remove(&a,"a",&id,D).await?;
 while snapshot(&b,&id)["at"]["revision"]!=2||snapshot(&c,&id)["at"]["revision"]!=2{
   anyhow::ensure!(started.elapsed()<Duration::from_secs(10));
   sleep(Duration::from_millis(1)).await;
 }
 println!("membership change visible on three nodes {} us",started.elapsed().as_micros());
 until(async||Ok(a.lines("a",&id).await?[101]["state"]=="delivered")).await?;
 assert_eq!(calls(&a,GROUP),2);
 for n in [&a,&b,&c]{
    assert!(!n.client().call("maild","maild.history",json!({})).await?.to_string().contains("session"));
    assert_eq!(calls(n,HELLO),0);
 }
 Ok(())
}

#[tokio::test(flavor="multi_thread")]
#[ignore="three loopback brokers"]
async fn random_three_nodes_and_restores()->Result<()>{

 let (mut a,mut b,mut c,_tmp)=trio().await?;
 let mut seed=std::env::var("CHAT_SEED").ok().and_then(|v|v.parse::<u64>().ok()).unwrap_or_else(||Uuid::new_v4().as_u128() as u64);
 println!("CHAT_SEED={seed}");
 let id=open(&a,&b,&c).await?;
 let (aa,bb,cc)=tokio::try_join!(backup(&mut a),backup(&mut b),backup(&mut c))?;
 let mut sent=vec![];
 for i in 0..24{
   seed=seed.wrapping_mul(6364136223846793005).wrapping_add(1);
   let pick=(seed>>32)%12;
   let (n,w,files)=match pick%3{0=>(&mut a,"a",&aa),1=>(&mut b,"b",&bb),_=>(&mut c,"c",&cc)};
   if pick<3{restore(n,files).await?;sent.retain(|(_,node)|*node!=n.name);}
   else if pick<6{n.start("").await?}
   else{
      let text=format!("step {i}");
      let msg=line(&id,&text);
      n.send(w,&msg).await?;
      n.send(w,&msg).await?;
      sent.push((text,n.name));
   }
   if i==4{a.send("a",&add(&id)).await?;count(&b,"d",&id,1).await?}
 }
 for (n,w) in [(&a,"a"),(&b,"b"),(&c,"c")]{
   n.send(w,&line(&id,n.name)).await?;
 }
 for (n,w) in [(&a,"a"),(&b,"b"),(&c,"c")]{
   until(async||{
     let rows=n.lines(w,&id).await?;
     Ok(["alpha","beta","gamma"].iter().all(|name|rows.as_array().unwrap().iter().any(|v|v["text"]==*name)))
   }).await?;
   assert_eq!(snapshot(&a,&id)["at"],snapshot(n,&id)["at"]);
   let rows=n.lines(w,&id).await?;
   let mut ids=std::collections::HashSet::new();
   for row in rows.as_array().unwrap(){assert!(ids.insert(row["lineId"].clone()));assert_ne!(row["state"],"failed")}
   for (text,node) in &sent{
     if *node==n.name{assert_eq!(rows.as_array().unwrap().iter().filter(|r|r["text"]==*text).count(),1)}
   }
 }
 Ok(())
}
