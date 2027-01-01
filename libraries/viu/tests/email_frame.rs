// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{
    bundle::Bundle,
    runtime::{Completion, Runtime},
};

fn complete(runtime: &Runtime, wakes: &mpsc::Receiver<()>) -> Completion {
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    done
}
fn isolated_runtime() -> (tempfile::TempDir, Runtime, mpsc::Receiver<()>) {
    timed_runtime(Default::default())
}

#[test]
#[ignore = "release timing of the Email page and redraw"]
fn one_thousand_messages_page_and_redraw() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.stream
  $page=$event.args.page
  if $event.args.setup then
    $active="desk";$box="in";$connected=true;$mailbox="Inbox"
    $boxes=[{id:"in",name:"Inbox",role:"inbox"}]
    $entries=[{id:"desk",name:"Email",url:"https://example.test",user:"user@example.test",enabled:true}]
    $wire_views.desk={state:"ready"};$wire_generations.desk=1
    $wire_list_targets.desk="stream"
    $body=$one_list_wire.project($page,[])
    $wire_data.desk={box:$box,boxes:$boxes,one_list:$page,one_list_base:"stream",items:$body.items,emails:$body.emails}
    $mail_emails=$body.emails
    $rows=$one_list_items.rows($active,nil,gold_rows($mail_emails),fn($stamp)=compact_date($stamp),$body.items)
  else
    $job={account:"desk",entry:$entries[0],generation:1,purpose:"item-page",args:{mailbox:"in",item_base:"stream",item_side:"past",cursor:$event.args.cursor}}
    one_list_page_completed($job,{rc:0,body:$one_list_wire.project($page,[])})
  end
  publish_email()
end
"#);
    let (_home, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    let mail = |n: usize, title: &str| {
        json!({
            "id": format!("mail-{n}"), "kind": "mail", "at": 1_798_610_000_000u64 - n as u64 * 60_000,
            "title": title, "who": [{"name":"Alex Example","email":"alex@example.test"}], "unread": n % 3 == 0
        })
    };
    let reply = |rows: Vec<Value>, cursor: &str| {
        json!({
            "accountId":"server","now":1_798_610_000_000u64,"past":{"rows":rows,"cursor":cursor,"total":1200},
            "ahead":{"rows":[],"total":0},"states":{"Email":"1"}
        })
    };
    let ctx = egui::Context::default();
    viu::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
    let draw = |view: &mut viu::view::SceneView| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 740.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        );
        ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        output.drop_without_applying_deltas();
        assert!(view.current_revision_drawn());
    };
    for size in [500, 750, 1_000] {
        let mut timings = Vec::new();
        for run in 0..5 {
            let warm = reply(
                (0..size - 50)
                    .map(|n| mail(n, "Team meeting notes"))
                    .collect(),
                "next",
            );
            runtime
                .event("test.stream".into(), json!({"setup":true,"page":warm}))
                .unwrap();
            let model = complete(&runtime, &rx).model.unwrap();
            let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
            draw(&mut view);
            let next = reply(
                (size - 50..size)
                    .map(|n| mail(n, "Team meeting notes"))
                    .collect(),
                "older",
            );
            let started = std::time::Instant::now();
            runtime
                .event("test.stream".into(), json!({"cursor":"next","page":next}))
                .unwrap();
            let model = complete(&runtime, &rx).model.unwrap();
            let returned = started.elapsed();
            assert_eq!(
                model["values"]["emails"]["rows"].as_array().unwrap().len(),
                size
            );
            view.apply_model(model).unwrap();
            let page_applied = started.elapsed();
            draw(&mut view);
            let page = started.elapsed();
            let mut changed = view.model().clone();
            changed["values"]["emails"]["rows"][2]["cells"][2] =
                json!(format!("Tomorrow 18:{:02}", 50 + run));
            let started = std::time::Instant::now();
            view.apply_model(changed).unwrap();
            let applied = started.elapsed();
            draw(&mut view);
            timings.push((
                returned.as_secs_f64() * 1000.0,
                page.as_secs_f64() * 1000.0,
                page_applied.as_secs_f64() * 1000.0,
                applied.as_secs_f64() * 1000.0,
                started.elapsed().as_secs_f64() * 1000.0,
            ));
        }
        println!(
            "EMAIL_{size}_MS (email model, page to frame, page applied, changed model apply, changed row to frame): {timings:?}"
        );
    }
}

fn timed_runtime(timers: viu::timers::Timers) -> (tempfile::TempDir, Runtime, mpsc::Receiver<()>) {
    let root = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let runtime = Runtime::with_services(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        viu::runtime::Services {
            application_roots: Some(root.path().to_owned()),
            timers: Some(timers),
            ..Default::default()
        },
    );
    (root, runtime, rx)
}

#[test]
fn reader_date_uses_session_zone() {
    // Isolate TZ from the parallel test process and chrono's local-zone cache.
    if std::env::var_os("EMAIL_DATE_ZONE_CHILD").is_none() {
        for zone in ["Australia/Brisbane", "Australia/Melbourne"] {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "reader_date_uses_session_zone", "--nocapture"])
                    .env("EMAIL_DATE_ZONE_CHILD", "1")
                    .env("TZ", zone)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        return;
    }
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(
        r#"
on test.date
  $message={id:"e1",date:$event.args.stamp,text:"Body"}
  $q=require($event.args.quoting);$e={id:"a",user:"user@example.test",label:"Example"}
  $forward=$q.make("email.forward",$e,$message,{},{}).body
  $quoted=$q.make("email.reply",$e,$message,{},{quote_on_reply:true,reply_position:"above"}).body
  publish_email();reply(0,json_encode({forward:$forward,quoted:$quoted}))
end
"#,
    );
    let (_home, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    let brisbane = [
        ("2026-11-13T03:51:00Z", "Nov 13 13:51"),
        ("2026-11-13T23:51:00Z", "Nov 14 09:51"),
        ("Fri, 13 Nov 2026 05:51:00 +0200", "Nov 13 13:51"),
        ("invalid", ""),
    ];
    let melbourne = [
        ("2026-10-03T15:59:00Z", "Oct 04 01:59"),
        ("2026-10-03T16:01:00Z", "Oct 04 03:01"),
        ("2026-04-04T15:59:00Z", "Apr 05 02:59"),
        ("2026-04-04T16:01:00Z", "Apr 05 02:01"),
        ("Fri, 13 Nov 2026 05:51:00 +0200", "Nov 13 14:51"),
        ("invalid", ""),
    ];
    let cases = if std::env::var("TZ").unwrap() == "Australia/Brisbane" {
        &brisbane[..]
    } else {
        &melbourne[..]
    };
    for &(stamp, expected) in cases {
        runtime
            .event("test.date".into(), json!({"stamp":stamp,"quoting":PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email/quoting.mix")}))
            .unwrap();
        let done = complete(&runtime, &rx);
        assert_eq!(done.model.unwrap()["values"]["message-date"], expected);
        let body = done.reply.unwrap().body;
        assert!(
            body["forward"]
                .as_str()
                .unwrap()
                .contains(&format!("Date: {expected}\n"))
        );
        if !expected.is_empty() {
            assert!(body["quoted"].as_str().unwrap().contains(&expected[7..]));
        }
    }
}

/// The timer and the window's focus both start a new connect. No worker runs
/// here, so its own reason in the page's text shows that it was tried.
#[test]
fn an_account_waiting_for_its_server_says_so_and_tries_on_the_timer_and_the_focus() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.waiting
  $entries=[{id:"a",name:"Fixture",label:"Fixture",url:"https://example.test",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}];$active="a"
  $wire_generations.a=0;$wire_views.a={state:"failed",error:"No answer from https://example.test"}
  $wire_retry=if $event.args.waiting then {a:10000} else {} end
  publish_email();reply(0,"{}")
end
"#);
    let (_home, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    let mut state = |command: &str, args: serde_json::Value| {
        runtime.event(command.into(), args).unwrap();
        complete(&runtime, &rx).model.unwrap()["account_state"].clone()
    };
    assert_eq!(
        state("test.waiting", json!({"waiting":false})),
        "No answer from https://example.test"
    );
    for (command, args) in [
        (
            "viu.timer",
            json!({"timer":"email-connect-a","value":{"kind":"connect","account":"a","generation":0}}),
        ),
        ("viu.window.focused", json!({})),
    ] {
        assert_eq!(
            state("test.waiting", json!({"waiting":true})),
            "No answer from https://example.test. Email keeps trying to connect."
        );
        assert_eq!(
            state(command, args),
            "Mail worker unavailable. Email keeps trying to connect.",
            "{command}"
        );
    }
}

#[test]
fn desk_accounts_file_and_maild_string_sender_mount_before_and_after_connect() {
    let root = tempfile::tempdir().unwrap();
    let account_path = root.path().join("accounts.json");
    std::fs::write(&account_path, json!({"accounts":[{"id":"local","label":"Desk local mail","password_file":root.path().join("password"),"submit_service":"maild","url":"http://127.0.0.1:4310","user":"mix@example.test"}]}).to_string()).unwrap();
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[account_path.to_str().unwrap().into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.desk
  $p=require($event.args.protocol)
  $mail_emails=$p.emails($event.args.messages)
  $active="local";$wire_views.local={state:"ready",unread:1};$connected=true
  $boxes=map(["Inbox","Drafts","Sent","Junk","Trash","Archive"],fn($name)={id:lower($name),name:$name,parentId:nil,role:lower($name),totalEmails:if contains(["Inbox","Sent"],$name) then 1 else 0 end,unreadEmails:if $name=="Inbox" then 1 else 0 end})
  $wire_data.local={boxes:$boxes,emails:$mail_emails};$box="inbox";$rows=gold_rows($mail_emails);$total=2
  $places_ratio=0.18000000715255737;$list_ratio=1-0.41999998688697815
  publish_email();reply(0,json_encode({emails:$mail_emails}))
end
"#);
    let (_home, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    let initial = complete(&runtime, &rx).model.unwrap();
    assert_eq!(
        initial["navigation"]["initial"]["rows"][0]["cells"],
        json!(["Desk local mail"])
    );
    viu::tree_table::validate(&initial["navigation"]["initial"]).unwrap();
    viu::gold_frame::mount(&bundle.scene, initial).unwrap();
    let mut messages = vec![
        json!({"id":"inbox-1","from":"mix@example.test","keywords":{},"receivedAt":"2026-11-06T14:26:33.705Z","subject":"Welcome to MixViu"}),
        json!({"id":"sent-1","from":"mix@example.test","keywords":{},"receivedAt":"2026-11-06T14:26:33.705Z","subject":"Welcome to MixViu"}),
    ];
    for oversized in [false, true] {
        if oversized {
            messages[0]["subject"] = json!("😀".repeat(5000));
            messages[0]["from"] = json!([{"name":"λ".repeat(5000),"email":"mix@example.test"}]);
        }
        runtime
            .event("test.desk".into(), json!({"messages":messages,"protocol":PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email/protocol.mix")}))
            .unwrap();
        let done = complete(&runtime, &rx);
        let model = done.model.unwrap();
        for table in ["navigation", "native_table", "pim_table"] {
            viu::tree_table::validate(&model[table]["initial"]).unwrap();
        }
        let cells = &model["native_table"]["initial"]["rows"][0]["cells"];
        assert_eq!(cells.as_array().unwrap().len(), 3);
        if !oversized {
            assert_eq!(cells[0], "Welcome to MixViu");
            assert_eq!(cells[1], "mix@example.test");
        } else {
            assert!(cells[0].as_str().unwrap().ends_with('…'));
            assert!(cells[0].as_str().unwrap().len() <= 4096);
            assert!(cells[1].as_str().unwrap().len() <= 4096);
            assert_eq!(
                done.reply.unwrap().body["emails"][0]["subject"],
                messages[0]["subject"]
            );
        }
        viu::gold_frame::mount(&bundle.scene, model).unwrap();
    }
}

#[test]
fn modern_mail_row_projection_measures_2000_distinct_dates() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.rows
  $began=monotonic();$projected=gold_rows($event.args.emails)
  reply(0,json_encode({rows:len($projected),first:$projected[0],milliseconds:(monotonic()-$began)*1000}))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    let emails=(0..2000).map(|n|json!({"id":format!("email-{n}"),"subject":format!("A realistic message {n}"),"from":[{"name":"Example Sender","email":"sender@example.test"}],"receivedAt":datetime::DateTime::from_timestamp(1794000000+n*120,0).unwrap().to_rfc3339(),"keywords":{},"hasAttachment":n%3==0})).collect::<Vec<_>>();
    runtime
        .event("test.rows".into(), json!({"emails":emails}))
        .unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.rc, 0, "{}", reply.body);
    assert_eq!(reply.body["rows"], 2000);
    assert_eq!(reply.body["first"]["strong"], true);
    assert_eq!(reply.body["first"]["cells"][1], "Example Sender");
    eprintln!(
        "Email modern 2000-row projection: {} ms",
        reply.body["milliseconds"]
    );
}

#[test]
fn folder_selection_pages_before_writing_and_cancel_cap_and_mailbox_fence_stop_late_pages() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.selection
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",enabled:true}];$active="a";$box="inbox";$total=1200
  $wire_sessions.a={};$wire_generations.a=1;$wire_data.a={box:$box};$mail_selection=["e1","e2"];$mail_everything=true
  $wire_views.a={state:"ready"};$wire_running={block1:true,block2:true,block3:true,block4:true}
  selection_act("delete");$first=values($wire_pending)[0]
  $deferred=$mail_form==nil and len(keys($wire_pending))==1 and $first.command=="email.ids" and $first.args.offset==0
  selection_cancel("a",true);$wire_pending={};$wire_waiting=[]
  selection_completed($first,{rc:0,body:{ids:["late"],total:1}})
  $cancelled=$mail_form==nil and len(keys($wire_pending))==0 and $mail_everything and $status=="Cancelled: nothing was changed."
  $total=5001;selection_act("delete");$capped=$mail_form==nil and len(keys($wire_pending))==0 and contains($status,"5,001")
  $total=1200;selection_act("delete");$job=values($wire_pending)[0];$wire_pending={};$wire_waiting=[]
  selection_completed($job,{rc:0,body:{ids:map(range(0,499),fn($i)="e"..to_string($i)),total:1200}})
  $second=values($wire_pending)[0];$page2=$mail_form==nil and $second.args.offset==500;$wire_pending={};$wire_waiting=[]
  selection_completed($second,{rc:0,body:{ids:map(range(500,999),fn($i)="e"..to_string($i)),total:1200}})
  $third=values($wire_pending)[0];$page3=$mail_form==nil and $third.args.offset==1000;$wire_pending={};$wire_waiting=[]
  selection_completed($third,{rc:0,body:{ids:map(range(1000,1199),fn($i)="e"..to_string($i)),total:1200}})
  $done=$mail_form.kind=="delete" and len($mail_form.ids)==1200 and $mail_form.ids[1199]=="e1199" and len(keys($wire_pending))==0
  $mail_form=nil;selection_act("delete");$job=values($wire_pending)[0];$wire_pending={};$wire_waiting=[];$wire_data.a.box="other"
  selection_completed($job,{rc:0,body:{ids:["late"],total:1}})
  reply(0,json_encode({deferred:$deferred,cancelled:$cancelled,capped:$capped,page2:$page2,page3:$page3,done:$done,fenced:$mail_form==nil and len(keys($wire_pending))==0}))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime.event("test.selection".into(), json!({})).unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.rc, 0, "{}", reply.body);
    for key in [
        "deferred",
        "cancelled",
        "capped",
        "page2",
        "page3",
        "done",
        "fenced",
    ] {
        assert_eq!(reply.body[key], true, "{key}: {}", reply.body);
    }
}

#[test]
fn suggest_timer_keeps_the_core_module_for_later_publishes() {
    // Handler bodies share app.mix's module scope: the suggest branch of
    // `on viu.timer` once bound its composer to $c, replacing
    // $c=require("core.mix"), and every later publish faulted with
    // "undefined function 'model'" (seen on a desk, gold 42f15fc6).
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(
        r#"
on test.publish.after.suggest
  publish_email();reply(0,json_encode({published:true}))
end
"#,
    );
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    for window in ["no-such-composer", "another"] {
        runtime
            .event(
                "viu.timer".into(),
                json!({"value":{"kind":"suggest","window":window,"account":"a","field":"to","text":"cy","query":"cy"}}),
            )
            .unwrap();
        complete(&runtime, &rx);
    }
    runtime
        .event("test.publish.after.suggest".into(), json!({}))
        .unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.body["published"], true);
}

#[test]
fn compose_launch_keeps_one_fixed_root_and_owner_close_waits_for_children() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--compose".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.root
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}];$active="a"
  composer_launch();$root=$compose_root
  $composers[$root].revision=1;$composers[$root].body="Root text"
  $child=composer_open({subject:"Other"}).body.window
  composer_close($root);$held=$compose_owner_closing and not $composers[$root].confirm and len(keys($composers))==2
  publish_email();reply(0,json_encode({root:$root,child:$child,held:$held,info:composer_snapshot(surface_info())}))
end
on test.root.child.close
  composer_close($event.args.window);publish_email();reply(0,json_encode({waiting:$composers[$compose_root].confirm,root:$compose_root}))
end
on test.root.cancel
  composer_close($compose_root,"cancel");publish_email();reply(0,json_encode({alive:$composers[$compose_root]!=nil,closing:$compose_owner_closing}))
end
on test.root.account.gone
  $entries=[];composer_reconcile();publish_email()
  reply(0,json_encode({parked:$composers[$compose_root].parked,closing:$chrome.window_close,drafts:len($compose_restore),body:$compose_restore[0].body}))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime.event("test.root".into(), json!({})).unwrap();
    let done = complete(&runtime, &rx);
    let reply = done.reply.unwrap();
    assert_eq!(reply.body["held"], true);
    assert_eq!(reply.body["info"]["compose_windows"][0]["root"], true);
    let model = done.model.unwrap();
    assert_eq!(model["native_windows"].as_array().unwrap().len(), 1);
    let root = &model["native_root"];
    assert_eq!(root["key"], reply.body["root"]);
    viu::gold_frame::mount(root["scene"].as_str().unwrap(), root["model"].clone()).unwrap();
    runtime
        .event(
            "test.root.child.close".into(),
            json!({"window":reply.body["child"]}),
        )
        .unwrap();
    assert_eq!(complete(&runtime, &rx).reply.unwrap().body["waiting"], true);
    runtime.event("test.root.cancel".into(), json!({})).unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.body["alive"], true);
    assert_eq!(reply.body["closing"], false);
    runtime
        .event("test.root.account.gone".into(), json!({}))
        .unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.body["parked"], true);
    assert_eq!(reply.body["closing"], true);
    assert_eq!(reply.body["drafts"], 1);
    assert_eq!(reply.body["body"], "Root text");
}

/// A message whose every field was cleared again closes without a question and
/// leaves no draft. Anything a person could miss still asks.
#[test]
fn a_blank_message_closes_without_a_question_and_leaves_no_draft() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--compose".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
fn test_draft($key)=path_join(viu_app_dirs("email").state,"drafts/"..$composers[$key].draft_id..".json")
fn test_open()
  $key=composer_open({}).body.window
  $composers[$key].subject="Hello";$composers[$key].revision=1;composer_save($key)
  $composers[$key].subject="";$composers[$key].revision=2
  return $key
end
on test.blank
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"Kind regards",identities:[]}];$active="a"
  $out={}
  $key=test_open();$path=test_draft($key);$out.signature=$composers[$key].body;$out.saved=exists($path)
  composer_close($key);$out.cleared={open:$composers[$key]!=nil,draft:exists($path)}
  $key=test_open();$path=test_draft($key);$composers[$key].body=" \n";$composers[$key].to="  "
  composer_close($key);$out.no_signature={open:$composers[$key]!=nil,draft:exists($path)}
  for $field in ["to","cc","bcc","reply_to","subject","body"]
    $key=test_open();$composers[$key][$field]="x"
    composer_close($key);$out[$field]=$composers[$key].confirm;composer_close($key,"discard")
  end
  $key=test_open();$composers[$key].attachments=["/tmp/report.pdf"]
  composer_close($key);$out.attachment=$composers[$key].confirm;composer_close($key,"discard")
  $key=test_open();$composers[$key].attempt={submission:"unknown"}
  composer_close($key);$out.attempt=$composers[$key].confirm;composer_close($key,"discard")
  $key=test_open();$path=test_draft($key);$composers[$key].restored=true;$composers[$key].revision=0
  composer_close($key);$out.restored_blank={open:$composers[$key]!=nil,draft:exists($path)}
  $key=test_open();$composers[$key].subject="x";$composers[$key].restored=true;$composers[$key].revision=0
  composer_close($key);$out.restored=$composers[$key].confirm;composer_close($key,"discard")
  $key=test_open();$path=test_draft($key)
  $entries=[];composer_reconcile();$out.aside_signature=len($compose_restore)
  $compose_restore=[];$entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}]
  $key=test_open();$path=test_draft($key)
  $entries=[];composer_reconcile();$out.aside={offered:len($compose_restore),draft:exists($path)}
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[{id:"one",name:"One",address:"one@example.test",signature:"First",reply_to:nil},{id:"two",name:"Two",address:"two@example.test",signature:"Second",reply_to:"answers@example.test"}]}]
  $key=composer_open({from:"two@example.test"}).body.window;$composers[$key].revision=1;composer_save($key);$path=test_draft($key)
  $out.second_signature=$composers[$key].body;composer_close($key);$out.second={open:$composers[$key]!=nil,draft:exists($path)}
  publish_email();reply(0,json_encode($out))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime.event("test.blank".into(), json!({})).unwrap();
    let body = complete(&runtime, &rx).reply.unwrap().body;
    assert_eq!(body["signature"], "\n\n-- \nKind regards\n");
    assert_eq!(body["saved"], true, "the typed text was autosaved first");
    let gone = json!({"open":false,"draft":false});
    assert_eq!(body["cleared"], gone);
    assert_eq!(body["no_signature"], gone);
    assert_eq!(body["restored_blank"], gone);
    for asks in [
        "to",
        "cc",
        "bcc",
        "reply_to",
        "subject",
        "body",
        "attachment",
        "attempt",
        "restored",
    ] {
        assert_eq!(body[asks], true, "{asks} must still ask");
    }
    // The account and its signature are gone, so the text that is left is kept.
    assert_eq!(body["aside_signature"], 1);
    assert_eq!(body["aside"], json!({"offered":0,"draft":false}));
    // The signature of the sender that was chosen, not of the first one.
    assert_eq!(body["second_signature"], "\n\n-- \nSecond\n");
    assert_eq!(body["second"], gone);
}

/// The first window stays when its account goes. An autosave that was still
/// waiting must not bring the removed draft back.
#[test]
fn a_blank_first_window_set_aside_is_not_saved_again() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--compose".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.aside
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}];$active="a"
  $key=composer_open({}).body.window;$compose_root=$key
  $path=path_join(viu_app_dirs("email").state,"drafts/"..$composers[$key].draft_id..".json")
  composer_intent({window:$key,id:"compose-body",action:"edit",value:"Hello"});composer_save($key);$saved=exists($path)
  composer_intent({window:$key,id:"compose-body",action:"edit",value:""})
  if $event.args.gone then $entries=[];composer_reconcile() end
  publish_email();reply(0,json_encode({saved:$saved,parked:$composers[$key].parked==true,draft:exists($path)}))
end
"#);
    for gone in [false, true] {
        let timers = viu::timers::Timers::default();
        let (_root, mut runtime, rx) = timed_runtime(timers.clone());
        runtime.load(program.clone()).unwrap();
        complete(&runtime, &rx);
        runtime
            .event("test.aside".into(), json!({"gone":gone}))
            .unwrap();
        let body = complete(&runtime, &rx).reply.unwrap().body;
        assert_eq!(body, json!({"saved":true,"parked":gone,"draft":!gone}));
        std::thread::sleep(Duration::from_millis(600));
        let autosaves = timers
            .poll()
            .0
            .iter()
            .filter(|due| due["value"]["kind"] == "draft")
            .count();
        assert_eq!(autosaves, usize::from(!gone), "account gone: {gone}");
    }
}

/// A message can be typed into at once: the first empty field has the keyboard,
/// or the text when both are filled in, with the caret where an answer goes.
#[test]
fn a_message_puts_the_keyboard_where_typing_starts() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--compose".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(
        r#"
fn test_focus($a)=test_focus_in(composer_open($a).body.window)
fn test_parked($a)
  global $composers
  $key=composer_open($a).body.window;$composers[$key].parked=true
  return test_focus_in($key)
end
fn test_restored($d)
  global $compose_restore
  $compose_restore=[merge({id:"kept",account:"a",cc:"",bcc:"",body:"Kept",attachments:[]},$d)]
  return test_focus_in(composer_restore_answer("restore").body.window)
end
fn test_focus_in($key)
  $id=$composers[$key].draft_id
  $all=[]
  $m=composer_models({})
  for $w in filter(concat($m.native_windows,[$m.native_root]),fn($w)=$w!=nil)
    $h=$w.model.headers.initial
    if $h.identity==$id then $all=[map(filter($h.fields,fn($f)=$f.focus==true),fn($f)=$f.id),$h.focus_instance==$id];$n=$w.model.native_focus;if $n!=nil then push($all,[$n.id,$n.selection,$n.serial==$id]) end end
  end
  composer_close($key,"discard")
  return $all
end
on test.focus
  $reply={to:["x@example.test"],subject:"Re: Hello",body:"Zoë wrote:\n> Hi\n\n\n",reply_quote:"Zoë wrote:\n> Hi"}
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}];$active="a"
  reply(0,json_encode([test_focus({}),test_focus({to:["x@example.test"]}),test_focus({subject:"Hello"}),test_focus({to:["x@example.test"],subject:"Hello"}),test_focus(merge($reply,{reply_position:"above"})),test_focus(merge($reply,{reply_position:"below"})),test_restored({to:"",subject:"Hello"}),test_restored({to:"x@example.test",subject:"Hello"}),test_parked($reply)]))
end
"#,
    );
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime.event("test.focus".into(), json!({})).unwrap();
    let body = complete(&runtime, &rx).reply.unwrap().body;
    assert_eq!(
        body,
        json!([
            [["to"], true],
            [["subject"], true],
            [["to"], true],
            [[], true, ["compose-body", [0, 0], true]],
            [[], true, ["compose-body", [0, 0], true]],
            [[], true, ["compose-body", [17, 17], true]],
            [["to"], true],
            [[], true, ["compose-body", [0, 0], true]],
            [[], true]
        ])
    );
}

/// The autosave removes the file of a message whose every field was cleared, so
/// a crash after that does not offer an empty draft at the next start.
#[test]
fn a_cleared_message_leaves_no_autosaved_draft() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--compose".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
$test_key=nil
on test.edit
  if $test_key==nil then
    $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true,signature:"",identities:[]}];$active="a"
    $test_key=composer_open({}).body.window
  end
  composer_intent({window:$test_key,id:"compose-body",action:"edit",value:$event.args.body})
  if $event.args.sending then $composers[$test_key].attempt={submission:"unknown"} end
  publish_email();reply(0,json_encode({window:$test_key}))
end
on test.draft
  reply(0,json_encode({draft:exists(composer_draft_path($composers[$test_key])),error:$composers[$test_key].error}))
end
fn test_draft($key)=exists(composer_draft_path($composers[$key]))
on test.attachment
  $path=$event.args.path;$key=composer_open({}).body.window;$out=[]
  for $how in ["remove","clear"]
    $rc=composer_attachments("email.compose.attachment.add",{window:$key,paths:[$path]}).rc;$out=concat($out,[$rc,test_draft($key)])
    $rc=if $how=="remove" then composer_attachments("email.compose.attachment.remove",{window:$key,path:$path}).rc else composer_command($key,"compose.attachments.clear").rc end
    $out=concat($out,[$rc,test_draft($key)])
  end
  reply(0,json_encode({out:$out}))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    for (body, sending, kept) in [
        ("Hello", false, true),
        ("", false, false),
        ("", false, false),
        ("Again", false, true),
        // A send whose outcome is not known is kept, whatever the fields say.
        ("", true, true),
    ] {
        runtime
            .event("test.edit".into(), json!({"body":body,"sending":sending}))
            .unwrap();
        let window = complete(&runtime, &rx).reply.unwrap().body["window"].clone();
        runtime
            .event(
                "viu.timer".into(),
                json!({"timer":"draft","value":{"kind":"draft","window":window}}),
            )
            .unwrap();
        complete(&runtime, &rx);
        runtime.event("test.draft".into(), json!({})).unwrap();
        let state = complete(&runtime, &rx).reply.unwrap().body;
        let expected = json!({"draft":kept,"error":null});
        assert_eq!(state, expected, "{body:?}, sending: {sending}");
    }
    // The only attachment removed, by its own button and by the menu.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    runtime
        .event("test.attachment".into(), json!({"path":path}))
        .unwrap();
    assert_eq!(
        complete(&runtime, &rx).reply.unwrap().body["out"],
        json!([0, true, 0, false, 0, true, 0, false])
    );
}

#[test]
fn connected_email_model_mounts_all_panes_and_draws_native_rows() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.ready
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true}];$active="a"
  $wire_views.a={state:"ready",unread:1};$connected=true;$tree_open=["a"]
  $boxes=[{id:"inbox",name:"Inbox",role:"inbox",parentId:nil,totalEmails:1,unreadEmails:1}]
  $mail_emails=[{id:"e1",subject:"Hello",from:[{name:"Example",email:"sender@example.test"}],receivedAt:"2026-11-07T08:00:00Z",keywords:{}}]
  $wire_data.a={boxes:$boxes,emails:$mail_emails};$box="inbox";$rows=gold_rows($mail_emails);$total=1
  publish_email();reply(0,"{}")
end
on test.pim
  $wire_data.a.calendars=[{id:"calendar-1",name:"Personal"}]
  $wire_data.a.calendar="calendar-1"
  $wire_data.a.events=[{id:"event-1",title:"A real event",start:"2026-11-07T08:00:00Z",end:"2026-11-07T09:00:00Z",calendarId:"calendar-1",data:{description:"Details"}}]
  $wire_data.a.open_event="event-1"
  surface_mode("calendar");publish_email();reply(0,"{}")
end
on test.footer
  $composers["compose-1"].reply_quote="On today, Example wrote:\n> Hello"
  $composers["compose-1"].reply_signature=""
  $composers["compose-1"].reply_position="above"
  $composers["compose-1"].body="Typed\n\nOn today, Example wrote:\n> Hello\n"
  $composers["compose-1"].stale={account:"a",generation:0,address:"new@example.test"}
  $composers["compose-1"].error="The server is unavailable"
  publish_email();reply(0,"{}")
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime.event("test.ready".into(), json!({})).unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    assert_eq!(model["native_table"]["initial"]["rows"][0]["strong"], true);
    let compact_model = model.clone();
    let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040.0, 680.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    // The lines between the panes stop where the panes do, above the status line.
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 680.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    );
    let status = view.geometry["gold-status-text"].top();
    let lines = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::LineSegment { points, .. }
                if points[0].x == points[1].x && (points[1].y - points[0].y).abs() > 300.0 =>
            {
                Some((
                    points[0].x,
                    points[0].y.max(points[1].y).min(clipped.clip_rect.bottom()),
                ))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    output.drop_without_applying_deltas();
    assert!(
        lines.len() >= 2 && lines.iter().any(|(x, _)| *x < 300.0),
        "the line beside the sidebar is missing: {lines:?}"
    );
    assert!(
        lines.iter().all(|(_, end)| *end <= status + 1.0),
        "the status line starts at {status}, lines end at {lines:?}"
    );
    // The gap below each pane's panel does not make the pane taller.
    let panes = view.geometry["workspace"].bottom();
    assert!(
        panes <= status + 1.0,
        "the panes end at {panes}, the status line starts at {status}"
    );
    // Nor in the compact layout, which shows one pane at a time.
    let mut compact = viu::gold_frame::mount(&bundle.scene, compact_model).unwrap();
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 680.0),
                )),
                ..Default::default()
            },
            |ui| {
                compact.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(
        !compact.geometry.contains_key("places-pane"),
        "not compact: {:?}",
        compact.geometry
    );
    let panes = compact.geometry["workspace"].bottom();
    let status = compact.geometry["gold-status-text"].top();
    assert!(
        panes <= status + 1.0,
        "the compact pane ends at {panes}, the status line starts at {status}"
    );
    // Folders, list and reader start at 20, 30 and 50 percent of the window.
    // Each part measured here is a little narrower than its pane.
    let whole = view.geometry["workspace"].width();
    for (id, share) in [
        ("places-pane", 0.2),
        ("message-list", 0.3),
        ("reader-pane", 0.5),
    ] {
        let got = view.geometry[id].width() / whole;
        assert!(
            (share - 0.05..share + 0.01).contains(&got),
            "{id} has {got} of {whole} points, not {share}"
        );
    }
    assert!(view.geometry.contains_key("emails"));
    assert!(
        view.geometry
            .contains_key("account-tree.key.a/mailbox/inbox")
    );
    runtime.event("email.info".into(), json!({})).unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.rc, 0, "{}", reply.body);
    assert_eq!(reply.body["schema"], "email.v1");
    assert_eq!(
        reply.body["accounts"][0]["mail"]["emails"][0]["from"],
        "Example"
    );
    assert_eq!(
        reply.body["accounts"][0]["mail"]["emails"][0]["read"],
        false
    );
    runtime.event("test.pim".into(), json!({})).unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    assert_eq!(
        model["pim_table"]["initial"]["rows"][0]["cells"][0],
        "A real event"
    );
    assert_eq!(model["values"]["pim-body"], "Details");
    let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 680.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
    assert!(view.geometry.contains_key("pim-list.key.event-1"));
    runtime
        .event(
            "email.compose".into(),
            json!({"to":"user@example.test","subject":"Composer witness","body":"Native body"}),
        )
        .unwrap();
    let done = complete(&runtime, &rx);
    assert_eq!(done.reply.unwrap().rc, 0);
    let model = done.model.unwrap();
    let child = &model["native_windows"][0];
    assert_eq!(child["key"], "compose-1");
    let mut view =
        viu::gold_frame::mount(child["scene"].as_str().unwrap(), child["model"].clone()).unwrap();
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ui| {
            view.show(ui);
        },
    )
    .drop_without_applying_deltas();
    assert!(view.geometry.contains_key("compose-body"));
    assert!(view.geometry.contains_key("compose-headers"));
    runtime.event("test.footer".into(), json!({})).unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    let child = &model["native_windows"][0];
    let mut view =
        viu::gold_frame::mount(child["scene"].as_str().unwrap(), child["model"].clone()).unwrap();
    for _ in 0..4 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(view.geometry.contains_key("compose-position"));
    assert!(view.geometry.contains_key("compose-new-from"));
    assert!(view.geometry.contains_key("compose-error"));
    assert!(view.geometry["compose-body"].bottom() <= view.geometry["compose-footer"].top() + 1.0);
    assert!(view.geometry["compose-error"].bottom() < 701.0);
}

#[test]
fn long_emails_open_and_leave_the_window_working() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(
        r#"
on test.long
  $entries=[{id:"a",name:"Fixture",label:"Fixture",user:"user@example.test",email:"user@example.test",enabled:true}];$active="a"
  $wire_views.a={state:"ready",unread:0};$connected=true;$mode="mail"
  $message={id:"e1",subject:"Long",from:[{email:"sender@example.test"}]}
  $message[$event.args.part]=repeat("Zoë wrote a line.\n",$event.args.lines)
  $reader_markdown=$event.args.markdown
  publish_email();reply(0,"{}")
end
on test.long_fields
  $long=repeat("🙂 long ",2000);$mode=$event.args.mode;$status=$long
  $entries=[{id:"a",name:$long,label:$long,user:"user@example.test",email:"user@example.test",enabled:true}];$active="a"
  $wire_views.a={state:$event.args.state,error:$long,unread:0};$connected=true
  $boxes=[{id:"inbox",name:$long,role:"inbox"}];$box="inbox"
  $mail_emails=[{id:"e1",subject:$long,from:[{name:$long,email:$long}],receivedAt:"2026-11-07T08:00:00Z",keywords:{}}]
  $rows=gold_rows($mail_emails);$total=1
  $message={id:"e1",subject:$long,from:[{name:$long,email:$long}],to:map(range(1,3000),fn($n)={email:"user"..to_string($n).."@example.test"}),text:"Body",
    attachments:[{partId:"1",blobId:"b",name:$long,type:"image/png",size:1}]}
  $wire_data.a={boxes:$boxes,emails:$mail_emails,box:"inbox",
    calendars:[{id:"c",name:$long}],calendar:"c",open_event:"v",
    events:[{id:"v",title:$long,start:"2026-11-07T08:00:00Z",end:"2026-11-07T09:00:00Z",calendarId:"c",data:{description:$long}}],
    books:[{id:"k",name:$long}],book:"k",open_contact:"p",
    contacts:[{id:"p",name:$long,email:$long,phone:$long,company:$long,addressBookId:"k",data:{emails:{x:{address:$long}}}}]}
  $reader_transfers.a={e1:{"1":{state:"failed",detail:$long}}}
  $preview_owner={account:"a",generation:$wire_generations.a ?? 0,email:"e1",ticket:nil};$preview_entries={b:{state:"failed",reason:$long}}
  -- The two search boxes keep what is typed, so they refuse what they cannot show.
  for $id in ["contact-filter","search-mail"]
    if surface_intent({id:$id,action:"change",value:$long}).rc!=10 then raise("TEST",$id.." took a long value") end
  end
  publish_email();reply(0,"{}")
end
"#,
    );
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let draw = |model: Value, what: &str| {
        let mut view = viu::gold_frame::mount(&bundle.scene, model)
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040.0, 680.0),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui);
            },
        )
        .drop_without_applying_deltas();
    };
    // Whatever a sender, a server or a calendar can write, 18 kB of it.
    for (mode, state) in [
        ("mail", "ready"),
        ("calendar", "ready"),
        ("contacts", "ready"),
        ("mail", "failed"),
    ] {
        runtime
            .event(
                "test.long_fields".into(),
                json!({"mode":mode,"state":state}),
            )
            .unwrap();
        let model = complete(&runtime, &rx).model.unwrap();
        assert!(
            model["values"]["message-subject"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
        draw(model, &format!("long fields, {mode}, {state}"));
    }
    // 5 kB, 95 kB and 950 kB (the app holds no text over 1 MiB), as plain text, as
    // formatted text and as HTML source.
    for (part, markdown) in [("text", false), ("text", true), ("html", false)] {
        for lines in [300, 5_000, 50_000] {
            runtime
                .event(
                    "test.long".into(),
                    json!({"part":part,"markdown":markdown,"lines":lines}),
                )
                .unwrap();
            let model = complete(&runtime, &rx).model.unwrap();
            let shown = model["values"]["message-body"].as_str().unwrap();
            assert!(shown.starts_with("Zoë wrote a line.\n"));
            assert_eq!(
                shown.contains("too long to show in full"),
                lines == 50_000,
                "{part} with {lines} lines"
            );
            draw(model, &format!("{part} with {lines} lines"));
        }
    }
}

#[test]
fn reader_preview_ownership_follows_installed_reads_and_retires_stale_outputs() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &["--fixture".into()],
    )
    .unwrap();
    let mut program = bundle.program;
    program.source.push_str(r#"
on test.preview.fence
  $entries=[{id:"a",enabled:true,url:"https://example.test",user:"user@example.test",ca_file:nil}];$active="a"
  $wire_generations={a:2};$wire_data={a:{open_ticket:"installed"}};$wire_open_targets={a:"pending-new"}
  $attachments_inline=true;$mode="mail";$message={id:"current",attachments:[]}
  $preview_owner={account:"a",generation:2,email:"current",ticket:"installed"};$preview_epoch=2
  $preview_entries={current:{state:"shown",path:"current.png"}}
  viu_private_directory(viu_app_dirs("email").state)
  $path=path_join(viu_app_dirs("email").state,"stale-preview.png");viu_atomic_replace($path,"old output")
  $preview_jobs={old:{ticket:"old",epoch:1,blob:"previous",destination:$path}}
  preview_completed({account:"a",generation:1,entry:$entries[0],args:{ticket:"old"}},{rc:0,body:{}})
  previews_sync()
  reply(0,json_encode({epoch:$preview_epoch,current:$preview_entries.current.state,jobs:len(keys($preview_jobs)),removed:not exists($path)}))
end
"#);
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(program).unwrap();
    complete(&runtime, &rx);
    runtime
        .event("test.preview.fence".into(), json!({}))
        .unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(
        reply.body,
        json!({"epoch":2,"current":"shown","jobs":0,"removed":true})
    );
}

#[test]
fn email_empty_frame_draws_and_primary_button_keeps_native_intent() {
    let bundle = Bundle::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
        &[],
    )
    .unwrap();
    let (_root, mut runtime, rx) = isolated_runtime();
    runtime.load(bundle.program).unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    assert_eq!(model["no_accounts"], true);
    let mut view = viu::gold_frame::mount(&bundle.scene, model).unwrap();
    let ctx = egui::Context::default();
    viu::appearance::install(&ctx);
    let mut input = viu::input::Input::default();
    let mut intents = Vec::new();
    for step in 0..5 {
        if step == 2 {
            input
                .queue("click", &json!({"id":"open-settings"}), &mut view)
                .unwrap();
        }
        let events = if !input.now.is_empty() {
            std::mem::take(&mut input.now)
        } else {
            input.later.pop_front().unwrap_or_default()
        };
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040.0, 680.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                intents.extend(view.show(ui));
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(view.geometry["no-accounts"].top() >= view.geometry["gold-header"].bottom());
    assert!(view.geometry["open-settings"].bottom() < view.geometry["gold-status"].top());
    assert!(
        intents
            .iter()
            .any(|e| e.command == "email.intent" && e.body["id"] == "open-settings")
    );
    runtime
        .event("email.execute".into(), json!({"id":"mail.compose"}))
        .unwrap();
    let reply = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(reply.rc, 10);
    assert_eq!(reply.body["error_code"], "DISABLED");
    runtime
        .event("email.dialog".into(), json!({"open":"about"}))
        .unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    assert_eq!(
        model["native_overlays"][0]["definition"]["initial"]["title"],
        "About Email"
    );
    runtime
        .event("email.dialog".into(), json!({"open":"shortcuts"}))
        .unwrap();
    let refused = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(refused.rc, 10);
    assert_eq!(refused.body["error_code"], "DIALOG_OPEN");
    runtime
        .event("email.dialog".into(), json!({"answer":"done"}))
        .unwrap();
    let closed = complete(&runtime, &rx).reply.unwrap();
    assert_eq!(closed.rc, 0);
    assert!(closed.body["dialog"].is_null());
    runtime
        .event("email.dialog".into(), json!({"open":"shortcuts"}))
        .unwrap();
    let model = complete(&runtime, &rx).model.unwrap();
    let widget = viu::widgets::Widget::decode(&model["native_overlays"][0]["definition"]).unwrap();
    assert!(widget.initial["grid"].as_array().unwrap().len() > 12);
    let mut overlays = viu::widgets::Widgets::default();
    for _ in 0..3 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040.0, 680.0),
                )),
                ..Default::default()
            },
            |ui| {
                overlays.widget(ui, &widget, &model);
            },
        )
        .drop_without_applying_deltas();
    }
    assert!(
        overlays.geometry["email-help"].height() > 400.0,
        "shortcut rows were not drawn"
    );
}

#[test]
fn email_keeps_pane_shares_and_leaves_the_old_ones_alone() {
    // `places` and `reader` beside `panes` changed by themselves once.
    for (ui, places, reader) in [
        ("{}", 0.2, 0.625),
        ("{places: 0.11, reader: 0.3}", 0.2, 0.625),
        (
            "{places: 0.11, reader: 0.3, panes: {places: 0.25, reader: 0.5}}",
            0.25,
            0.5,
        ),
    ] {
        let (root, mut runtime, rx) = isolated_runtime();
        let dir = root.path().join("email/config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.conf.mix"),
            format!("schema_version: 2\nui: {ui}\n"),
        )
        .unwrap();
        let mut program = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
            &[],
        )
        .unwrap()
        .program;
        program.source.push_str(
            "\non test.panes\n  reply(0,json_encode({allowed:$config_save_allowed,ui:config_value().ui}))\nend\n",
        );
        runtime.load(program).unwrap();
        complete(&runtime, &rx);
        runtime.event("test.panes".into(), json!({})).unwrap();
        let body = complete(&runtime, &rx).reply.unwrap().body;
        assert_eq!(body["allowed"], true, "{ui}");
        let saved = &body["ui"]["panes"];
        for (name, want) in [("places", places), ("reader", reader)] {
            let got = saved[name].as_f64().unwrap();
            assert!((got - want).abs() < 1e-9, "{ui}: {name} is {got}");
            assert!(
                body["ui"].get(name).is_none(),
                "{ui}: {name} is saved twice"
            );
        }
    }
}

#[test]
fn email_config_keeps_poisoned_files_and_migrates_the_pinned_legacy_identity() {
    for (raw, legacy) in [
        ("schema_version: 9\nui: {}\n", false),
        ("schema_version: $executable\n", false),
        (
            "schema_version: 1\naccount: {url: \"https://mail.example.test\", email: \"User@example.test\", password: \"fixture-only\"}\nui: {places: 0.2}\n",
            true,
        ),
    ] {
        let (root, mut runtime, rx) = isolated_runtime();
        let dir = root.path().join("email/config");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.conf.mix");
        std::fs::write(&path, raw).unwrap();
        let mut program = Bundle::load(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email"),
            &[],
        )
        .unwrap()
        .program;
        program.source.push_str(r#"
on test.config
  reply(0,json_encode({allowed:$config_save_allowed,migration:$config_migration,entries:$entries,saved:if $config_legacy==nil then config_save() else false end}))
end
"#);
        runtime.load(program).unwrap();
        complete(&runtime, &rx);
        runtime.event("test.config".into(), json!({})).unwrap();
        let body = complete(&runtime, &rx).reply.unwrap().body;
        if legacy {
            let mut seed = 0xcbf29ce484222325_u64;
            for byte in b"https://mail.example.test\0user@example.test" {
                seed ^= u64::from(*byte);
                seed = seed.wrapping_mul(0x100000001b3);
            }
            let expected = format!("acct-{}", &blake3::hash(&seed.to_le_bytes()).to_hex()[..12]);
            assert_eq!(body["migration"]["entry"]["id"], expected);
            assert_eq!(body["migration"]["stage"], "ready");
            assert!(dir.join("secrets.conf.mix").is_file());
        } else {
            assert_eq!(body["allowed"], false);
            assert_eq!(body["saved"], false);
            assert_eq!(body["entries"], json!([]));
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
    }
}
