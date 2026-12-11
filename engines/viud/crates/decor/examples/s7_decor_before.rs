use decor::theme::{ChromeTheme, rgba8};
use decor::layout::{ChromeStyle, DecoFontFamily, DecoFontWeight, Srgba};
fn main() {
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let theme = theme::theme::Theme::for_context(design::DesignContext {scheme, mode, style: Some(design::Style::Adwaita), ..Default::default()});
            for style in ChromeStyle::ALL {
                let chrome = ChromeTheme::from_read(style, theme.dictionary(), DecoFontFamily::SystemUi, DecoFontWeight(400), 14.0);
                for (name, colour) in inventory(&chrome) {
                    let [r,g,b,a] = rgba8(colour);
                    println!("DECOR_BEFORE {},{},{style:?},{name},{r:02X}{g:02X}{b:02X}{a:02X}", scheme.name(), mode.name());
                }
            }
        }
    }
}
fn inventory(chrome: &ChromeTheme) -> Vec<(String, Srgba)> {
    let c = &chrome.deco.colors;
    let mut out = vec![];
    for (name, colour) in [("titlebar_focused", c.titlebar_focused), ("titlebar_unfocused", c.titlebar_unfocused), ("titlebar_divider", c.titlebar_divider), ("title_text_focused", c.title_text_focused), ("title_text_unfocused", c.title_text_unfocused), ("border_focused", c.border_focused), ("border_unfocused", c.border_unfocused)] {out.push((name.into(), colour));}
    for (name, b) in [("close", &chrome.deco.buttons.close), ("minimize", &chrome.deco.buttons.minimize), ("maximize", &chrome.deco.buttons.maximize), ("menu", &chrome.deco.buttons.menu)] {
        for (slot, colour) in [("fill_idle", b.fill_idle), ("fill_hover", b.fill_hover), ("fill_pressed", b.fill_pressed), ("fill_unfocused", b.fill_unfocused), ("glyph", b.glyph), ("glyph_hover", b.glyph_hover)] {out.push((format!("{name}.{slot}"), colour));}
    }
    let p = &chrome.palette;
    for (name, pair) in [("base", p.base), ("secondary", p.secondary), ("primary", p.primary), ("destructive", p.destructive), ("muted", p.muted)] {
        out.push((format!("palette.{name}.surface"), pair.surface)); out.push((format!("palette.{name}.foreground"), pair.foreground));
    }
    for (name, c) in [("border", p.border), ("ring", p.ring), ("window_border", p.window_border), ("window_border_inactive", p.window_border_inactive)] {out.push((format!("palette.{name}"), c));}
    out
}
