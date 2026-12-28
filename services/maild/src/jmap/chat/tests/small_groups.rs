// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::time::Instant;

const C:&str="carol@example.com";
const D:&str="dan@example.com";
const E:&str="eva@example.com";
const F:&str="fred@example.com";
const G:&str="gus@example.com";

fn first(to:&[&str])->Value{json!({"to":to,"lineId":Uuid::new_v4(),"text":"first"})}
fn say(id:&Value,text:&str)->Value{json!({"id":id,"lineId":Uuid::new_v4(),"text":text})}
fn change(id:&Value,kind:&str,target:&Value)->Value{
    json!({"id":id,"lineId":Uuid::new_v4(),"text":"",(kind):[target]})
}

impl Fixture {
    fn six(&self)->[i32;6]{
        [self.alice,self.bob,create_account(&self.db,C),create_account(&self.db,D),create_account(&self.db,E),create_account(&self.db,F)]
    }
    async fn group_row(&self,a:i32,id:&Value)->Value {
        self.chat_call(a,"Chat/get",json!({"ids":[id]})).await.unwrap()["list"][0].clone()
    }
    async fn history(&self,a:i32,id:&Value)->Vec<Value>{
        let mut all=vec![];
        let mut after=0;
        loop{
            let page=self.chat_call(a,"Chat/lines",json!({"chatId":id,"after":after,"limit":200})).await.unwrap();
            for line in page["lines"].as_array().unwrap(){after=line["seq"].as_i64().unwrap();all.push(line.clone())}
            if page["more"]!=true{return all}
        }
    }
    async fn member_id(&self,id:&Value,address:&str)->Value{
        self.group_row(self.alice,id).await["members"].as_array().unwrap().iter().find(|p|p["email"]==address).unwrap()["id"].clone()
    }
    fn clear_rate(&self){self.db.conn.lock().unwrap().execute("DELETE FROM mail_chat_rate",[]).unwrap();}
    async fn discard_group(&self,id:&Value,line:&Value)->Value{
        let key=id.as_str().unwrap();
        self.chat_call(self.alice,"Chat/set",json!({"update":{(key):{"discard":line["lineId"]}}})).await.unwrap()["updated"][key]["discard"].clone()
    }
}

#[tokio::test(flavor="multi_thread",worker_threads=4)]
async fn six_writers_in_order(){
    let f=Arc::new(Fixture::new().await);
    let accounts=f.six();
    let id=f.send(f.alice,first(&[BOB,C,D,E,F])).await["chatId"].clone();
    let mut writers=tokio::task::JoinSet::new();
    for a in accounts{
        let (f,id)=(f.clone(),id.clone());
        writers.spawn(async move{for n in 0..50{f.send(a,say(&id,&format!("{a}/{n}"))).await;}});
    }
    while let Some(done)=writers.join_next().await{done.unwrap()}
    for a in accounts{
        let lines=f.history(a,&id).await;
        assert_eq!(lines.len(),301);
        for b in accounts{
            let prefix=format!("{b}/");
            let found:Vec<_>=lines.iter().filter_map(|l|l["text"].as_str().unwrap().strip_prefix(&prefix)).collect();
            assert_eq!(found,(0..50).map(|n|n.to_string()).collect::<Vec<_>>());
        }
    }
}

#[tokio::test]
async fn four_forms_retry_after_leave_and_delete(){
    let f=Fixture::new().await;
    f.six();
    let start=first(&[BOB,C]);
    let sent=f.send(f.alice,start.clone()).await;
    let id=&sent["chatId"];
    let mut linked=first(&[BOB]); linked["parentId"]=id.clone();
    let child=f.send(f.alice,linked.clone()).await;
    assert_eq!(f.group_row(f.bob,&child["chatId"]).await["parentId"],*id);
    let add=change(id,"add",&json!(D));
    f.send(f.alice,add.clone()).await;
    let leave=change(id,"remove",&f.member_id(id,ALICE).await);
    f.send(f.alice,leave.clone()).await;
    assert_eq!(f.group_row(f.alice,id).await["left"],true);
    f.store.delete_email(f.alice,item(&sent["id"])).unwrap();
    for mut args in [start,linked,add,leave] {
        let again=f.send(f.alice,args.clone()).await;
        assert_eq!(again["lineId"],args["lineId"]);
        args["text"]=json!("changed");
        assert_eq!(f.refuse(f.alice,args).await["type"],"invalidProperties");
    }
    assert_eq!(f.history(f.bob,id).await.len(),3);
}

#[tokio::test]
async fn outsider_and_colliding_ids(){
    let f=Fixture::new().await;
    let [a,b,c,d,_,_]=f.six();
    let start=first(&[BOB,C]);
    let id=f.send(a,start.clone()).await["chatId"].clone();
    let mut other=say(&id,"other");other["lineId"]=start["lineId"].clone();
    f.send(b,other).await;
    let lines=f.history(c,&id).await;
    assert_ne!(lines[0]["lineId"],lines[1]["lineId"]);
    let unknown=json!(Uuid::new_v4());
    let mut failures=Vec::new();
    for key in [&id,&unknown]{
        assert!(f.group_row(d,key).await.is_null());
        assert!(f.chat_call(d,"Chat/lines",json!({"chatId":key})).await.is_err());
        let set=f.chat_call(d,"Chat/set",json!({"update":{(key.as_str().unwrap()):{"muted":true}}})).await.unwrap();
        assert_eq!(set["notUpdated"][key.as_str().unwrap()]["type"],"notFound");
        failures.push(f.refuse(d,say(key,"outside")).await);
        failures.push(f.refuse(d,change(key,"add",&json!(D))).await);
        let mut linked=first(&[BOB]);linked["parentId"]=key.clone();
        failures.push(f.refuse(d,linked).await);
    }
    assert_eq!(failures[..3],failures[3..]);
    let lookup=json!({"lineId":start["lineId"],"to":[BOB,C],"topic":""});
    assert!(f.chat_call(d,"Chat/lookup",lookup.clone()).await.unwrap()["chatId"].is_null());
    assert_eq!(f.chat_call(a,"Chat/lookup",lookup).await.unwrap()["chatId"],id);
    assert_eq!(email::query(&f.db,&f.store,d,json!({(PROPERTY):{"show":"chats"}})).await.unwrap()["total"],0);
    f.send(a,change(&id,"remove",&f.member_id(&id,BOB).await)).await;
    assert!(f.refuse(b,say(&id,"outside")).await["description"].as_str().unwrap().contains("left"));
}

#[tokio::test]
async fn last_seat_and_mutual_removal(){
    let f=Fixture::new().await;
    f.six();create_account(&f.db,G);
    let id=f.send(f.alice,first(&[BOB,C,D,E])).await["chatId"].clone();
    let race=|account,args|f.request(account,json!({(PROPERTY):args}));
    let (x,y)=tokio::join!(race(f.alice,change(&id,"add",&json!(F))),race(f.bob,change(&id,"add",&json!(G))));
    let won=|v:&Value|v["created"]["line"]["state"]=="delivered";
    assert_ne!(won(&x),won(&y),"{x} {y}");
    let a=f.member_id(&id,ALICE).await;
    let b=f.member_id(&id,BOB).await;
    let (x,y)=tokio::join!(race(f.alice,change(&id,"remove",&b)),race(f.bob,change(&id,"remove",&a)));
    assert_ne!(won(&x),won(&y),"{x} {y}");
    assert_eq!(f.group_row(3,&id).await["members"].as_array().unwrap().len(),5);
}

#[tokio::test]
async fn removed_address_has_no_seat(){
    let f=Fixture::new().await;
    f.six();
    let id=f.send(f.alice,first(&[BOB,C,D,E,F])).await["chatId"].clone();
    let old=f.member_id(&id,BOB).await;
    f.db.conn.lock().unwrap().execute("DELETE FROM accounts WHERE id=?1",[f.bob]).unwrap();
    let new=create_account(&f.db,BOB);
    f.refuse(new,say(&id,"no")).await;
    f.send(f.alice,change(&id,"add",&json!(BOB))).await;
    assert_ne!(old,f.member_id(&id,BOB).await);
    assert_eq!(f.history(new,&id).await.len(),1);
}

#[tokio::test]
async fn rejoin_drops_old_and_intervening_lines(){
    let f=Fixture::new().await;
    let [a,b,_,d,_,_]=f.six();
    let id=f.send(a,first(&[BOB,C])).await["chatId"].clone();
    f.update_quota(b,1500);
    let pending=say(&id,&"x".repeat(600));
    f.send(a,pending.clone()).await;
    f.send(a,change(&id,"remove",&f.member_id(&id,BOB).await)).await;
    f.send(a,say(&id,"between")).await;
    f.send(a,change(&id,"add",&json!(D))).await;
    f.send(a,change(&id,"add",&json!(BOB))).await;
    f.update_quota(b,0);
    f.send(a,pending).await;
    for account in [b,d]{
        let history=f.history(account,&id).await;
        assert!(history.iter().all(|l|l["text"]!="between" && l["text"].as_str().unwrap().len()<100));
        assert_eq!(history.last().unwrap()["event"]["add"][0]["email"],BOB);
    }
}
