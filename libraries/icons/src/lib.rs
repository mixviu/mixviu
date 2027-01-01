// SPDX-License-Identifier: MIT OR Apache-2.0
//! Lucide 1.54.0 SVGs (ISC and MIT; see NOTICE). No renderer dependency.

/// Paint independently of the icon's stroke geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    /// Opaque white, for tinting at draw time.
    Mask,
    Solid([u8; 4]),
}

/// Logical size of the standard top-bar glyphs (and toolkit's 16 pt icons).
/// Stroke tokens retain their existing appearance at this size.
pub const REFERENCE_SIZE: f32 = 16.0;

/// Finite UI draw size, preserving layout dimensions within the adapter range.
pub fn draw_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(8.0, 64.0)
    } else {
        REFERENCE_SIZE
    }
}

/// Size policy for UI raster sources and their texture identities. Half-point steps
/// bound animated sizes to 113 variants; non-finite input uses the baseline.
/// Keep the same value for rendering and cache keys.
pub fn logical_size(size: f32) -> f32 {
    (draw_size(size) * 2.0).round() / 2.0
}

/// Render at a logical draw size, keeping line thickness independent of size.
/// Output scaling belongs to the rasteriser: do not pass physical pixels here.
pub fn render_sized(icon: Icon, stroke: f32, size: f32, paint: Paint) -> String {
    assert!(size.is_finite() && size > 0.0, "positive logical icon size");
    render(icon, stroke * REFERENCE_SIZE / size, paint)
}

/// Render an embedded Lucide icon. Artwork and third-party SVGs are excluded.
pub fn render(icon: Icon, stroke: f32, paint: Paint) -> String {
    let [r, g, b, a] = match paint {
        Paint::Mask => [255; 4],
        Paint::Solid(rgba) => rgba,
    };
    icon.svg()
        .replace("currentColor", &format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
        .replace("stroke-width=\"2\"", &format!("stroke-width=\"{stroke}\""))
}

/// Multiply a premultiplied draw tint by the former mask colour, keeping
/// mask alpha/colour policy out of SVG textures.
pub fn tint(tint: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    let channel =
        |i: usize| (u32::from(tint[i]) * u32::from(mask[i]) * u32::from(mask[3]) / 65025) as u8;
    [
        channel(0),
        channel(1),
        channel(2),
        (u16::from(tint[3]) * u16::from(mask[3]) / 255) as u8,
    ]
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarItem {
    pub command: String,
    pub icon: String,
    pub tooltip: String,
    pub enabled: bool,
    pub toggled: bool,
}

pub const TAIL: &[&[&str]] = &[
    &["help.macros"],
    &["app.runner", "view.search"],
    &["help.shortcuts", "help.keys"],
    &["view.mode"],
];

pub fn standard(command: &str) -> bool {
    TAIL.iter().any(|ids| ids.contains(&command))
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bar {
    pub revision: u64,
    pub items: Vec<BarItem>,
}

impl Bar {
    pub fn valid(&self) -> bool {
        self.items.len() <= 128
            && self.items.iter().enumerate().all(|(i, item)| {
                !item.command.is_empty()
                    && item.command.len() <= 128
                    && item.command.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || b == b'.'
                            || b == b'-'
                            || b == b'_'
                    })
                    && Icon::from_name(&item.icon).is_some()
                    && item.tooltip.len() <= 2048
                    && self.items[..i]
                        .iter()
                        .all(|other| other.command != item.command)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adapter_sizes_are_finite_bounded_and_quantised() {
        for size in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            assert_eq!(logical_size(size), REFERENCE_SIZE);
        }
        assert_eq!(logical_size(0.0), 8.0);
        assert_eq!(logical_size(-1.0), 8.0);
        assert_eq!(logical_size(f32::MAX), 64.0);
        assert_eq!(logical_size(16.24), 16.0);
        assert_eq!(logical_size(16.26), 16.5);
        assert_eq!(draw_size(16.26), 16.26);
        let sizes: std::collections::BTreeSet<_> = (0..100_000)
            .map(|step| logical_size(step as f32 / 1000.0).to_bits())
            .collect();
        assert_eq!(sizes.len(), 113);
    }

    #[test]
    #[should_panic(expected = "positive logical icon size")]
    fn direct_sized_render_still_rejects_bad_input() {
        render_sized(Icon::Bell, 1.5, f32::NAN, Paint::Mask);
    }

    #[test]
    fn sized_stroke_preserves_the_reference_and_compensates_larger_icons() {
        for icon in Icon::ALL {
            for stroke in [1.5, 2.5] {
                assert_eq!(
                    render_sized(*icon, stroke, REFERENCE_SIZE, Paint::Mask),
                    render(*icon, stroke, Paint::Mask)
                );
                assert_eq!(
                    render_sized(*icon, stroke, 24.0, Paint::Mask),
                    render(*icon, stroke * 2.0 / 3.0, Paint::Mask)
                );
            }
        }
    }

    #[test]
    fn names_round_trip_and_bars_reject_unknown_or_duplicate_items() {
        for icon in Icon::ALL {
            assert_eq!(Icon::from_name(icon.name()), Some(*icon));
        }
        let item = BarItem {
            command: "file.save".into(),
            icon: "save".into(),
            tooltip: "Save".into(),
            enabled: true,
            toggled: false,
        };
        let mut bar = Bar {
            revision: 1,
            items: vec![item.clone()],
        };
        assert!(bar.valid());
        bar.items.push(item);
        assert!(!bar.valid());
        bar.items.pop();
        bar.items[0].icon = "unknown-icon".into();
        assert!(!bar.valid());
    }
}

macro_rules! icons {
    ($($variant:ident => $file:literal),+ $(,)?) => {
        /// The icons the toolkit ships. Add an icon by copying its SVG from
        /// the pinned Lucide release into `assets/` and listing it here.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant),+ }

        impl Icon {
            /// Every shipped icon.
            pub const ALL: &[Icon] = &[$(Icon::$variant),+];

            /// The Lucide name.
            pub fn name(self) -> &'static str {
                match self { $(Icon::$variant => $file),+ }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|icon| icon.name() == name)
            }

            pub fn svg(self) -> &'static str {
                match self {
                    $(Icon::$variant => include_str!(concat!("../assets/", $file, ".svg"))),+
                }
            }
        }
    };
}

icons! {
    Accessibility => "accessibility",
    Activity => "activity",
    AppWindow => "app-window",
    ArrowDown => "arrow-down",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUp => "arrow-up",
    AudioLines => "audio-lines",
    BatteryMedium => "battery-medium",
    Bell => "bell",
    BellRing => "bell-ring",
    Blocks => "blocks",
    Bluetooth => "bluetooth",
    BookUser => "book-user",
    Bot => "bot",
    Calculator => "calculator",
    Calendar => "calendar",
    CalendarClock => "calendar-clock",
    Camera => "camera",
    Check => "check",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    ChevronsLeft => "chevrons-left",
    ChevronsRight => "chevrons-right",
    Circle => "circle",
    CircleAlert => "circle-alert",
    CircleCheck => "circle-check",
    Clock => "clock",
    Command => "command",
    Contact => "contact",
    Copy => "copy",
    Cpu => "cpu",
    Crop => "crop",
    Disc => "disc",
    Download => "download",
    Ellipsis => "ellipsis",
    EllipsisVertical => "ellipsis-vertical",
    EthernetPort => "ethernet-port",
    ExternalLink => "external-link",
    Eye => "eye",
    EyeOff => "eye-off",
    File => "file",
    FileArchive => "file-archive",
    FileCode => "file-code",
    FileCog => "file-cog",
    FileImage => "file-image",
    FileMusic => "file-music",
    FileSpreadsheet => "file-spreadsheet",
    FileTerminal => "file-terminal",
    FileText => "file-text",
    FileType => "file-type",
    FileVideoCamera => "file-video-camera",
    Film => "film",
    Flag => "flag",
    FlaskConical => "flask-conical",
    Folder => "folder",
    FolderInput => "folder-input",
    FolderOpen => "folder-open",
    FolderPlus => "folder-plus",
    Forward => "forward",
    Globe => "globe",
    GripHorizontal => "grip-horizontal",
    Hash => "hash",
    HardDrive => "hard-drive",
    Highlighter => "highlighter",
    House => "house",
    Inbox => "inbox",
    Image => "image",
    Info => "info",
    Keyboard => "keyboard",
    Languages => "languages",
    Layers => "layers",
    LayoutDashboard => "layout-dashboard",
    LayoutGrid => "layout-grid",
    LayoutTemplate => "layout-template",
    LoaderCircle => "loader-circle",
    LogOut => "log-out",
    Mail => "mail",
    MailOpen => "mail-open",
    Menu => "menu",
    MessageSquare => "message-square",
    Mic => "mic",
    Minus => "minus",
    Monitor => "monitor",
    Moon => "moon",
    Mouse => "mouse",
    MousePointer2 => "mouse-pointer-2",
    MoveUpRight => "move-up-right",
    Music => "music",
    NotebookPen => "notebook-pen",
    Package => "package",
    Palette => "palette",
    PanelLeft => "panel-left",
    PanelRight => "panel-right",
    PanelBottom => "panel-bottom",
    PanelTop => "panel-top",
    Paperclip => "paperclip",
    Pause => "pause",
    Pencil => "pencil",
    PenTool => "pen-tool",
    Play => "play",
    Plug => "plug",
    Plus => "plus",
    Power => "power",
    Presentation => "presentation",
    Printer => "printer",
    Redo2 => "redo-2",
    RefreshCw => "refresh-cw",
    Reply => "reply",
    ReplyAll => "reply-all",
    Rocket => "rocket",
    RotateCw => "rotate-cw",
    Save => "save",
    Scan => "scan",
    ScrollText => "scroll-text",
    Search => "search",
    Send => "send",
    Server => "server",
    Shield => "shield",
    ShieldAlert => "shield-alert",
    Settings => "settings",
    Speaker => "speaker",
    Square => "square",
    SquareDashed => "square-dashed",
    SquarePen => "square-pen",
    SquareTerminal => "square-terminal",
    Star => "star",
    Sun => "sun",
    Touchpad => "touchpad",
    Trash => "trash",
    Type => "type",
    Undo2 => "undo-2",
    Unplug => "unplug",
    User => "user",
    UserMinus => "user-minus",
    UserPlus => "user-plus",
    Users => "users",
    Volume => "volume",
    Volume1 => "volume-1",
    Volume2 => "volume-2",
    VolumeX => "volume-x",
    Wifi => "wifi",
    WifiOff => "wifi-off",
    X => "x",
    ZoomIn => "zoom-in",
    ZoomOut => "zoom-out",
}
