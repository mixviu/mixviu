// SPDX-License-Identifier: MIT OR Apache-2.0
//! Weak lookup only. The painter's guard owns the native surface registration.
use super::*;
use std::sync::{Mutex,Weak};
use egui::{Context,ViewportId,Id};

struct Surface {
    id:u32,
    display:usize,
    conn:Connection,
}

pub struct SurfaceGuard(Arc<Surface>);

fn key(viewport:ViewportId)->Id { Id::unique(("toolkit.file-surface",viewport)) }

/// # Safety
/// Drop the guard before the native window or display can be destroyed.
pub unsafe fn register_surface(ctx:&Context,viewport:ViewportId,window:RawWindowHandle,display:RawDisplayHandle)->Option<SurfaceGuard>{
    let (RawDisplayHandle::Wayland(display),RawWindowHandle::Wayland(window))=(display,window) else{return None};
    let id=unsafe{wayland_client::backend::ObjectId::from_ptr(WlSurface::interface(),window.surface.as_ptr().cast()).ok()?};
    let backend=unsafe{wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())};
    let surface=Arc::new(Surface{id:id.protocol_id(),display:display.display.as_ptr() as usize,conn:Connection::from_backend(backend)});
    ctx.data_mut(|d|d.insert_temp(key(viewport),Arc::downgrade(&surface)));
    ctx.request_repaint_of(viewport);
    if viewport!=ViewportId::ROOT {ctx.request_repaint_of(ViewportId::ROOT);}
    Some(SurfaceGuard(surface))
}
