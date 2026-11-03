//! The fonts that come with the runner. The kit's icons are glyphs of an icon
//! font: without it they are empty boxes, and nothing can be asked of a person
//! who only wants to run an app, or of a sandbox that reads few folders.

use std::borrow::Cow;

use gpui::App;

/// `@phosphor-icons/web` 2.1.1, `src/fill/`, MIT: see `fonts/Phosphor-LICENSE`.
const PHOSPHOR_FILL: &[u8] = include_bytes!("../fonts/Phosphor-Fill.ttf");

pub(crate) fn load(cx: &mut App) {
    if let Err(e) = cx.text_system().add_fonts(vec![Cow::Borrowed(PHOSPHOR_FILL)]) {
        log::warn!("the icon font did not load, so icons show as empty boxes: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `<Icon name="...">` looks a name up in the kit, and the kit was generated
    /// from one version of the font: another could have moved or lost a glyph.
    #[test]
    fn every_icon_of_the_kit_is_in_the_font_it_asks_for() {
        let face = ttf_parser::Face::parse(PHOSPHOR_FILL, 0).unwrap();
        let family = face.names().into_iter().filter(|n| n.name_id == ttf_parser::name_id::FAMILY).find_map(|n| n.to_string());
        let icon = include_str!("../../../packages/kit/components/Icon.tsx");
        assert!(icon.contains(&format!("font=\"{}\"", family.unwrap())), "{icon}");

        let glyphs = include_str!("../../../packages/kit/lib/glyphs.ts");
        let codes: Vec<u32> = glyphs
            .split("\"\\u")
            .skip(1)
            .map(|rest| u32::from_str_radix(&rest[..4], 16).unwrap())
            .collect();
        assert!(codes.len() > 1000, "{}", codes.len());
        for code in codes {
            let c = char::from_u32(code).unwrap();
            assert!(face.glyph_index(c).is_some(), "U+{code:04X} is not in the font");
        }
    }
}
