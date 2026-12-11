use toolkit::Theme;
fn main() {
    for scheme in design::Scheme::REVISION_ONE {
        for mode in design::Mode::ALL {
            let theme = Theme::for_context(design::DesignContext {scheme, mode, style: Some(design::Style::Adwaita), ..Default::default()});
            let palette = editor::Palette::from_theme(&theme);
            for (name, c) in inventory(&palette) {
                let [r,g,b,a] = c.to_array();
                println!("EDITOR_BEFORE {},{},{name},{r:02X}{g:02X}{b:02X}{a:02X}", scheme.name(), mode.name());
            }
        }
    }
}
fn inventory(p: &editor::Palette) -> Vec<(String, egui::Color32)> {
    let mut out = vec![];
    for (name, c) in [("background", p.background), ("text", p.text), ("gutter_text", p.gutter_text), ("current_line", p.current_line), ("selection", p.selection), ("caret", p.caret), ("separator", p.separator), ("human_other", p.human_other), ("agent", p.agent), ("error", p.error), ("warning", p.warning), ("note", p.note)] {out.push((name.into(), c));}
    for (i, c) in p.highlight.iter().enumerate() {out.push((format!("highlight.{i}"), *c));}
    for (i, c) in p.ansi.iter().enumerate() {out.push((format!("ansi.{i}"), egui::Color32::from_rgb(c[0],c[1],c[2])));}
    out
}
