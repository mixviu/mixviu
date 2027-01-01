# Screenshot

Choose Area, Screen or Window, then use **Take** for a picture or **Record**
for a video. Both use the selected output, pointer and delay. The window
hides during capture. For an area recording, select the area before the delay
starts.

The top bar's **Stop recording** button and Screenshot's **Stop** button end
the recording. Screenshot shows encoding progress and offers **Cancel**. A
finished video shows its first frame, name, duration and size. Drag the handle
to give another app the video, or use **Show in Files**.

Videos go to `Videos/Recordings` under your home directory or the configured
XDG Videos folder. The Capture menu offers WebM (default), MP4 and Full size.
The default limits the longest side to 1920 pixels without enlarging smaller
captures. If a window or display change ends the recording early, Screenshot
shows the reason and renders the usable frames.

Unsaved takes from failed or cancelled encoding stay in Screenshot's private
state. Use **Try again** or **Discard**. Closing during a recording stops it
and waits for the video. After a crash, reopening Screenshot offers Stop for
a known running take, or Try again and Discard for a finished take. If the
compositor did not answer, **Try again** asks it once more; a recording that
runs then gets its Stop button back.

## Bus

- `screenshot.record.start` accepts the same arguments as `screenshot.capture`
  and answers when the recording starts.
- `screenshot.record.stop` requests Stop and answers when the request is accepted.
- `screenshot.recording` reads `{recording, started_at}`. Screenshot publishes
  the same fields on the topic of that name when they change.
- `screenshot.info` includes the phase, progress, last video and the compositor's
  original reason if it ended the take.
