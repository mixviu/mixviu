// SPDX-License-Identifier: MIT OR Apache-2.0
//! RFC 9610 §§2–4 through the authenticated production router.
use super::Fixture;
use serde_json::{Value, json};

#[tokio::test]
async fn rfc_initial_fetch_default_switch_and_dav_roundtrip() {
    let f=Fixture::new().await;
    let books=f.call("AddressBook/set",json!({"create":{"personal":{"name":"Personal"},"auto":{"name":"Autosaved","sortOrder":1}},"onSuccessSetIsDefault":"#personal"})).await;
    let personal=books["created"]["personal"]["id"].as_str().unwrap();
    let auto=books["created"]["auto"]["id"].as_str().unwrap();
    let response=f.request(json!([
        ["AddressBook/get",{"accountId":"1"},"0"],
        ["ContactCard/get",{"accountId":"1"},"1"]
    ])).await;
    let list=response["methodResponses"][0][1]["list"].as_array().unwrap();
    assert_eq!(list.iter().filter(|v|v["isDefault"]==true).count(),1);
    for v in list {assert!(v["isSubscribed"].is_boolean());assert!(v["shareWith"].is_null());assert_eq!(v["myRights"]["mayRead"],true);}
    let changed=f.call("AddressBook/set",json!({"onSuccessSetIsDefault":auto})).await;
    assert_eq!(changed["updated"][personal]["isDefault"],false);
    assert_eq!(changed["updated"][auto]["isDefault"],true);
    let card=f.call("ContactCard/set",json!({"create":{"joe":{
        "uid":"joe","addressBookIds":{personal:true},
        "name":{"full":"Joe Bloggs","components":[{"kind":"given","value":"Joe"},{"kind":"surname","value":"Bloggs"}],"isOrdered":true},
        "emails":{"0":{"contexts":{"private":true},"address":"joe.bloggs@example.com"}}
    }}})).await;
    let id=card["created"]["joe"]["id"].as_str().unwrap();
    let url=format!("{}/dav/addressbooks/1/{personal}/joe.vcf",f.url);
    let dav=f.client.get(&url).basic_auth("alice@example.com",Some("password")).send().await.unwrap();
    assert_eq!(dav.status(),200);
    assert!(dav.text().await.unwrap().contains("joe.bloggs@example.com"));
    let put=f.client.put(&url).basic_auth("alice@example.com",Some("password")).header("content-type","text/vcard").body("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:joe\r\nFN:Joseph Bloggs\r\nEMAIL:joe@example.com\r\nEND:VCARD\r\n").send().await.unwrap();
    assert!(put.status().is_success());
    let changes=f.call("ContactCard/changes",json!({"sinceState":card["newState"]})).await;
    assert_eq!(changes["updated"],json!([id]));
    let got=f.call("ContactCard/get",json!({"ids":[id,"absent"]})).await;
    assert_eq!(got["notFound"],json!(["absent"]));
    assert_eq!(got["list"][0]["name"]["full"],"Joseph Bloggs");
    let edit=f.call("ContactCard/set",json!({"update":{id:{"name/full":"Jo Bloggs"}}})).await;
    assert_eq!(edit["updated"][id],Value::Null);
    let text=f.client.get(&url).basic_auth("alice@example.com",Some("password")).send().await.unwrap().text().await.unwrap();
    assert!(text.contains("Jo Bloggs"),"{text}");
    let blocked=f.call("AddressBook/set",json!({"destroy":[personal]})).await;
    assert_eq!(blocked["notDestroyed"][personal]["type"],"addressBookHasContents");
    let destroyed=f.call("AddressBook/set",json!({"destroy":[personal],"onDestroyRemoveContents":true})).await;
    assert_eq!(destroyed["destroyed"],json!([personal]));
    assert!(f.call("ContactCard/get",json!({"ids":[id]})).await["list"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn filters_sorts_errors_and_account_isolation() {
    let f=Fixture::new().await;
    let b=f.call("AddressBook/set",json!({"create":{"b":{"name":"Book"}}})).await["created"]["b"]["id"].as_str().unwrap().to_owned();
    let cards=f.call("ContactCard/set",json!({"create":{
        "a":{"uid":"a","addressBookIds":{&b:true},"kind":"individual","created":"2024-01-01T00:00:00Z","name":{"full":"Alice Example","components":[{"kind":"given","value":"Alice"}]}},
        "z":{"uid":"z","addressBookIds":{&b:true},"kind":"group","created":"2025-01-01T00:00:00Z","members":{"a":true},"name":{"full":"Zed"}},
        "bad":{"addressBookIds":{&b:false}},"unknown":{"addressBookIds":{&b:true},"bogus":true}
    }})).await;
    assert_eq!(cards["notCreated"]["bad"]["type"],"invalidProperties");
    assert_eq!(cards["notCreated"]["unknown"]["type"],"invalidProperties");
    let a=&cards["created"]["a"]["id"];let z=&cards["created"]["z"]["id"];
    for filter in [json!({"name/given":"alice"}),json!({"text":"Example Alice"}),json!({"inAddressBook":b,"uid":"a"}),json!({"operator":"NOT","conditions":[{"kind":"group"}]}),json!({"createdBefore":"2025-01-01T00:00:00Z"})] {
        assert_eq!(f.call("ContactCard/query",json!({"filter":filter})).await["ids"],json!([a]));
    }
    assert_eq!(f.call("ContactCard/query",json!({"filter":{"hasMember":"a"}})).await["ids"],json!([z]));
    assert_eq!(f.call("ContactCard/query",json!({"sort":[{"property":"created","isAscending":false}]})).await["ids"],json!([z,a]));
    for (method,args,kind) in [
        ("ContactCard/query",json!({"filter":{"unknown":"x"}}),"unsupportedFilter"),
        ("ContactCard/query",json!({"sort":[{"property":"unknown"}]}),"unsupportedSort"),
        ("ContactCard/get",json!({"properties":["unknown"]}),"invalidArguments"),
        ("ContactCard/get",json!({"accountId":"2"}),"accountNotFound"),
        ("ContactCard/queryChanges",json!({"sinceQueryState":"0"}),"cannotCalculateChanges"),
        ("ContactCard/changes",json!({"sinceState":"999999999"}),"cannotCalculateChanges")
    ] {
        let mut args=args;if args.get("accountId").is_none(){args["accountId"]="1".into();}
        let r=f.request(json!([[method,args,"x"]])).await;
        assert_eq!(r["methodResponses"][0][0],"error","{r}");assert_eq!(r["methodResponses"][0][1]["type"],kind,"{r}");
    }
}
