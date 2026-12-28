// SPDX-License-Identifier: MIT OR Apache-2.0
//! Headless Wayland file transfer tests.
use super::*;
use std::{io::Read,os::unix::net::UnixStream,ptr::NonNull,sync::Mutex,time::{Duration,Instant}};
use wayland_client::globals::{registry_queue_init,GlobalListContents};
use wayland_server::{Client, DataInit, Display, DisplayHandle, GlobalDispatch, New, Resource, protocol as s};
use s::{wl_compositor,wl_data_device as device,wl_data_device_manager as manager,wl_data_offer as offer,wl_data_source as source,wl_pointer as pointer,wl_seat as seat,wl_surface};

#[derive(Default)]
struct State {
    ready: Option<s::wl_callback::WlCallback>,
    pointer: Option<pointer::WlPointer>,
    origin: Option<wl_surface::WlSurface>,
    target: Option<wl_surface::WlSurface>,
    device: Option<device::WlDataDevice>,
    source: Option<source::WlDataSource>,
    types: Vec<String>,
    copy: bool,
    started: bool,
    destroyed: bool,
}

#[derive(Default)]
struct Server(Arc<Mutex<State>>);

macro_rules! global {
    ($kind:ty, $bound:expr) => {
        impl GlobalDispatch<$kind,()> for Server {
            fn bind(_:&mut Self,_:&DisplayHandle,_:&Client,id:New<$kind>,_:&(),init:&mut DataInit<'_,Self>) {
                let value=init.init(id,());
                $bound(value);
            }
        }
    };
}
global!(wl_compositor::WlCompositor,drop);
global!(manager::WlDataDeviceManager,drop);
global!(seat::WlSeat,|seat:seat::WlSeat| seat.capabilities(seat::Capability::Pointer));

macro_rules! requests {
    ($kind:ty,$req:ty,|$state:ident,$item:ident,$request:ident,$init:ident| $body:block) => {
        impl wayland_server::Dispatch<$kind,()> for Server {
            fn request(server:&mut Self,_:&Client,$item:&$kind,$request:$req,_:&(),_:&DisplayHandle,$init:&mut DataInit<'_,Self>) {
                let mut guard=server.0.lock().unwrap();
                let $state=&mut *guard;
                $body
            }
        }
    };
}
requests!(wl_compositor::WlCompositor,wl_compositor::Request,|state,_item,request,init|{
    if let wl_compositor::Request::CreateSurface{id}=request {
        let surface=init.init(id,());
        if state.origin.is_none() {state.origin=Some(surface)} else {state.target=Some(surface)}
    }
});
requests!(wl_surface::WlSurface,wl_surface::Request,|state,_i,request,init|{
    if let wl_surface::Request::Frame{callback}=request {state.ready=Some(init.init(callback,()));}
});
requests!(s::wl_callback::WlCallback,s::wl_callback::Request,|_s,_i,_r,_init|{});
requests!(pointer::WlPointer,pointer::Request,|_s,_i,_r,_init|{});
requests!(seat::WlSeat,seat::Request,|state,_item,request,init|{
    if let seat::Request::GetPointer{id}=request {state.pointer=Some(init.init(id,()));}
});
requests!(manager::WlDataDeviceManager,manager::Request,|state,_item,request,init|{
    match request {
        manager::Request::GetDataDevice{id,..} => {state.device.get_or_insert(init.init(id,()));}
        manager::Request::CreateDataSource{id} => state.source=Some(init.init(id,())),
        _=>(),
    }
});
requests!(source::WlDataSource,source::Request,|state,_item,request,_init|{
    match request {
        source::Request::Offer{mime_type}=>state.types.push(mime_type),
        source::Request::SetActions{dnd_actions}=>state.copy=dnd_actions==wayland_server::WEnum::Value(manager::DndAction::Copy),
        source::Request::Destroy=>state.destroyed=true,
        _=>(),
    }
});
requests!(device::WlDataDevice,device::Request,|state,_item,request,_init|{
    if let device::Request::StartDrag{serial,origin,source,..}=request {
        assert_eq!(serial,42);
        assert_eq!(state.origin.as_ref(),Some(&origin));
        assert_eq!(state.source,source);
        assert!(state.copy);
        assert_eq!(state.types,[URI,TEXT]);
        state.started=true;
    }
});
requests!(offer::WlDataOffer,offer::Request,|state,_item,request,_init|{
    let source=state.source.as_ref().unwrap();
    match request {
        offer::Request::Receive{mime_type,fd}=>source.send(mime_type,fd.as_fd()),
        offer::Request::Finish=>source.dnd_finished(),
        _=>(),
    }
});

#[derive(Default)]
struct ClientApp(Option<WlDataOffer>);
impl Dispatch<WlRegistry,GlobalListContents> for ClientApp {
    fn event(_:&mut Self,_:&WlRegistry,_:wl_registry::Event,_:&GlobalListContents,_:&Connection,_:&QueueHandle<Self>){}
}
delegate_noop!(ClientApp: ignore WlCompositor);
delegate_noop!(ClientApp: ignore WlSurface);
delegate_noop!(ClientApp: ignore WlDataDeviceManager);
delegate_noop!(ClientApp: ignore WlSeat);
delegate_noop!(ClientApp: ignore WlDataOffer);
impl Dispatch<WlDataDevice,()> for ClientApp {
    fn event(state:&mut Self,_:&WlDataDevice,event:wl_data_device::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        if let wl_data_device::Event::Enter{id,..}=event {state.0=id;}
    }
    event_created_child!(ClientApp,WlDataDevice,[wl_data_device::EVT_DATA_OFFER_OPCODE=>(WlDataOffer,())]);
}

enum Case { Drop, Refuse, Cancel, Close, Dopus }
fn exercise(case:Case) {
    use std::os::fd::AsFd;
    let dopus=matches!(case,Case::Dopus);
    let (x,y,path):(f64,f64,String)=if dopus {
        serde_json::from_str(&std::env::var("MIX_TEST_DRAG_ROW").unwrap()).unwrap()
    } else {(10.,10.,String::new())};
    let mut server=Server::default();
    let state=server.0.clone();
    let mut display=Display::new().unwrap();
    let mut dh=display.handle();
    dh.create_global::<Server,wl_compositor::WlCompositor,()>(1,());
    dh.create_global::<Server,seat::WlSeat,()>(5,());
    dh.create_global::<Server,manager::WlDataDeviceManager,()>(3,());
    let (a,b)=UnixStream::pair().unwrap();
    let socket=if dopus {UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap())}else{a};
    dh.insert_client(socket,Arc::new(())).unwrap();
    let window=Connection::from_socket(b).unwrap();
    let (a,b)=UnixStream::pair().unwrap();
    let other=dh.insert_client(a,Arc::new(())).unwrap();
    let receiver=Connection::from_socket(b).unwrap();
    let (stop,done)=mpsc::channel();
    let deadline=Instant::now()+Duration::from_secs(8);
    let thread=std::thread::spawn(move ||{
        while matches!(done.try_recv(),Err(mpsc::TryRecvError::Empty)) && Instant::now()<deadline {
            display.dispatch_clients(&mut server).unwrap();
            display.flush_clients().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let wait=|check:fn(&State)->bool| {
        while !check(&state.lock().unwrap()) {
            assert!(Instant::now()<deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let surface=if dopus {
        wait(|s|s.ready.is_some());
        None
    } else {
    let (globals,mut queue)=registry_queue_init::<ClientApp>(&window).unwrap();
    let compositor:WlCompositor=globals.bind(&queue.handle(),1..=1,()).unwrap();
    let surface=compositor.create_surface(&queue.handle(),());
    queue.roundtrip(&mut ClientApp::default()).unwrap();
    Some(surface)
    };
    let (globals,mut target_queue)=registry_queue_init::<ClientApp>(&receiver).unwrap();
    let qh=target_queue.handle();
    let compositor:WlCompositor=globals.bind(&qh,1..=1,()).unwrap();
    let _target=compositor.create_surface(&qh,());
    let seat:WlSeat=globals.bind(&qh,1..=5,()).unwrap();
    let manager:WlDataDeviceManager=globals.bind(&qh,3..=3,()).unwrap();
    let _device=manager.get_data_device(&seat,&qh,());
    let mut target=ClientApp::default();
    target_queue.roundtrip(&mut target).unwrap();

    let (wake,awake)=mpsc::channel();
    // SAFETY: window and surface outlive the joined worker.
    let source=surface.as_ref().map(|surface|unsafe { Source::new(
        RawDisplayHandle::Wayland(raw_window_handle::WaylandDisplayHandle::new(NonNull::new(window.backend().display_ptr().cast()).unwrap())),
        RawWindowHandle::Wayland(raw_window_handle::WaylandWindowHandle::new(NonNull::new(surface.id().as_ptr().cast()).unwrap())),
        Arc::new(move || {let _=wake.send(());})
    ).unwrap() });
    wait(|s|s.pointer.is_some());
    {
        let s=state.lock().unwrap();
        let ptr=s.pointer.as_ref().unwrap();
        ptr.enter(40,s.origin.as_ref().unwrap(),x,y);
        ptr.button(42,10,LEFT,pointer::ButtonState::Pressed);
        ptr.motion(11,1100.,y);
        ptr.frame();
        if let Some(ready)=&s.ready {ready.done(11);}
    }
    let paths=vec!["/tmp/a #%.txt".to_string(),"/tmp/é".to_string()];
    if let Some(source)=&source {
    let ctx=egui::Context::default();
    let start=egui::pos2(10.,10.);
    let input=egui::RawInput{
        screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(100.,100.))),
        events:vec![egui::Event::PointerMoved(start),egui::Event::PointerButton{pos:start,button:egui::PointerButton::Primary,pressed:true,modifiers:Default::default()},egui::Event::PointerMoved(egui::pos2(200.,10.))],
        ..Default::default()
    };
    ctx.run_ui(input,|ui| {
        if ui.input(|i|i.pointer.primary_down()) {
            egui::DragAndDrop::set_payload(ui.ctx(),paths.clone());
            source.hand_off(ui.ctx(),&paths,||None);
        }
    }).drop_without_applying_deltas();
    assert!(!ctx.input(|i|i.pointer.primary_down()));
    assert!(egui::DragAndDrop::payload::<Vec<String>>(&ctx).is_none());
    }
    wait(|s|s.started);
    {
        let s=state.lock().unwrap();
        let src=s.source.as_ref().unwrap();
        match case {
            Case::Refuse=>src.cancelled(),
            Case::Cancel=>{src.dnd_drop_performed();src.cancelled();}
            Case::Close=>(),
            Case::Drop | Case::Dopus=>{
                let offer=other.create_resource::<offer::WlDataOffer,_,Server>(&dh,3,()).unwrap();
                let device=s.device.as_ref().unwrap();
                device.data_offer(&offer);
                for mime in &s.types {offer.offer(mime.clone());}
                device.enter(45,s.target.as_ref().unwrap(),1.,1.,Some(&offer));
                src.dnd_drop_performed();
                device.drop();
            }
        }
    }
    if matches!(case,Case::Drop | Case::Dopus) {
        target_queue.roundtrip(&mut target).unwrap();
        let offer=target.0.unwrap();
        let file_uri=format!("file://{path}\r\n");
        let expected=if dopus {[(URI,file_uri.as_str()),(TEXT,path.as_str())]} else {[(URI,"file:///tmp/a%20%23%25.txt\r\nfile:///tmp/%C3%A9\r\n"),(TEXT,"/tmp/a #%.txt\n/tmp/é")]};
        for (mime,expected) in expected {
            let (mut read,write)=UnixStream::pair().unwrap();
            read.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            offer.receive(mime.into(),write.as_fd());
            drop(write);
            receiver.flush().unwrap();
            let mut body=String::new();
            read.read_to_string(&mut body).unwrap();
            assert_eq!(body,expected);
        }
        offer.finish();
        receiver.flush().unwrap();
    }
    if let Some(source)=&source && !matches!(case,Case::Close) {
        awake.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(source.outcomes().collect::<Vec<_>>(),[Outcome{paths,dropped:matches!(case,Case::Drop)}]);
    }
    drop(source);
    wait(|s|s.destroyed);
    stop.send(()).unwrap();
    thread.join().unwrap();
}
#[test]
fn second_client_receives_paths(){exercise(Case::Drop)}
#[test]
fn refused_start(){exercise(Case::Refuse)}
#[test]
fn cancelled_after_release(){exercise(Case::Cancel)}
#[test]
fn app_closes_mid_drag(){exercise(Case::Close)}
#[test]
#[ignore = "peer for the lib-viu hosted Dopus test"]
fn receive_dopus_drag(){exercise(Case::Dopus)}
