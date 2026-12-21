// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
use pipewire as pw;
use pw::spa;
use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Check only BGR samples: neither the unused x byte nor row padding is content.
/// Refuse empty, truncated, or invalid layouts instead of counting them as frames.
fn content(
    bytes: &[u8],
    offset: usize,
    size: usize,
    stride: i32,
    width: u32,
    height: u32,
) -> Option<bool> {
    let row = usize::try_from(width).ok()?.checked_mul(4)?;
    let stride = usize::try_from(stride).ok()?;
    let height = usize::try_from(height).ok()?;
    if row == 0 || height == 0 || stride < row {
        return None;
    }
    let needed = stride.checked_mul(height - 1)?.checked_add(row)?;
    let chunk = bytes.get(offset..offset.checked_add(size)?)?;
    let image = chunk.get(..needed)?;
    let first = image[0];
    Some((0..height).any(|y| {
        image[y * stride..y * stride + row]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[..3].iter().any(|v| *v != first))
    }))
}

#[derive(Default)]
struct State {
    format: spa::param::video::VideoInfoRaw,
    frames: u32,
    content: bool,
    error: Option<String>,
}

pub fn consume(fd: OwnedFd, node: u32, wanted: u32) -> anyhow::Result<()> {
    pw::init();
    let started = Instant::now();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    // Use the portal's remote, including its permissions, rather than the default socket.
    let core = context.connect_fd_rc(fd, None)?;
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "screencast-probe",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let state = Rc::new(RefCell::new(State::default()));
    let _core_listener = core
        .add_listener_local()
        .error({
            let state = state.clone();
            let mainloop = mainloop.clone();
            move |_, _, _, message| {
                state.borrow_mut().error = Some(message.to_owned());
                mainloop.quit();
            }
        })
        .register();
    let _listener = stream
        .add_local_listener_with_user_data(state.clone())
        .state_changed({
            let mainloop = mainloop.clone();
            move |_, state, _, new| {
                if let pw::stream::StreamState::Error(error) = new {
                    state.borrow_mut().error = Some(error.to_owned());
                    mainloop.quit();
                }
            }
        })
        .param_changed({
            let mainloop = mainloop.clone();
            move |_, state, id, param| {
                if id == spa::param::ParamType::Format.as_raw()
                    && let Some(param) = param
                {
                    let mut state = state.borrow_mut();
                    if let Err(error) = state.format.parse(param) {
                        state.error = Some(format!("video format: {error:?}"));
                        mainloop.quit();
                    }
                }
            }
        })
        .process({
            let mainloop = mainloop.clone();
            move |stream, state| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(block) = buffer.datas_mut().first_mut() else {
                    return;
                };
                let offset = block.chunk().offset() as usize;
                let size = block.chunk().size() as usize;
                let stride = block.chunk().stride();
                let Some(bytes) = block.data() else { return };
                let mut state = state.borrow_mut();
                let dimensions = state.format.size();
                if state.format.format() != spa::param::video::VideoFormat::BGRx {
                    return;
                }
                if let Some(has_content) = content(
                    bytes,
                    offset,
                    size,
                    stride,
                    dimensions.width,
                    dimensions.height,
                ) {
                    state.frames += 1;
                    state.content |= has_content;
                    if state.frames >= wanted {
                        mainloop.quit();
                    }
                }
            }
        })
        .register()?;
    let offer = spa::pod::object! {
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(spa::param::format::FormatProperties::MediaType, Id, spa::param::format::MediaType::Video),
        spa::pod::property!(spa::param::format::FormatProperties::MediaSubtype, Id, spa::param::format::MediaSubtype::Raw),
        spa::pod::property!(spa::param::format::FormatProperties::VideoFormat, Id, spa::param::video::VideoFormat::BGRx),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(offer),
    )
    .map_err(|e| anyhow::anyhow!("format pod: {e:?}"))?
    .0
    .into_inner();
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [spa::pod::Pod::from_bytes(&bytes)
            .ok_or_else(|| anyhow::anyhow!("invalid format pod"))?],
    )?;
    let timer = mainloop.loop_().add_timer({
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });
    timer
        .update_timer(Some(Duration::from_secs(60)), None)
        .into_sync_result()?;
    mainloop.run();
    let state = state.borrow();
    println!(
        "{}",
        serde_json::json!({
            "width": state.format.size().width,
            "height": state.format.size().height,
            "format": format!("{:?}", state.format.format()),
            "frames": state.frames,
            "elapsed": started.elapsed().as_secs_f64(),
            "content": state.content,
        })
    );
    if let Some(error) = &state.error {
        anyhow::bail!("PipeWire: {error}");
    }
    anyhow::ensure!(
        state.frames >= wanted,
        "timed out: received {}/{} frames",
        state.frames,
        wanted
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::content;

    #[test]
    fn checks_pixels_not_padding_or_unused_channel() {
        let mut bytes = vec![
            99, 99, 7, 7, 7, 255, 7, 7, 7, 0, 42, 42, 7, 7, 7, 255, 7, 7, 7, 0,
        ];
        assert_eq!(content(&bytes, 2, 18, 10, 2, 2), Some(false));
        bytes[16] = 8;
        assert_eq!(content(&bytes, 2, 18, 10, 2, 2), Some(true));
        assert_eq!(content(&bytes, 2, 17, 10, 2, 2), None);
        assert_eq!(content(&bytes, 2, 19, 10, 2, 2), None);
        assert_eq!(content(&bytes, 2, 18, -10, 2, 2), None);
        assert_eq!(content(&bytes, 2, 18, 7, 2, 2), None);
        assert_eq!(content(&[], 0, 0, 0, 0, 0), None);
        assert_eq!(content(&bytes, usize::MAX, 1, 8, 2, 1), None);
    }
}
