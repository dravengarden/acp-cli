//! Colors. They follow the background of the terminal and what the terminal can show.

use std::sync::OnceLock;

use anstyle::{Effects, RgbColor};
use ratatui::style::{Color, Modifier, Style};
use xai_grok_markdown::{ColorLevel, MarkdownStyle, Syntect, get_color_level, set_polarity_safe_syntax};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Background {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub dim: Style,
    pub accent: Style,
    pub good: Style,
    pub bad: Style,
    pub warning: Style,
    /// Background of what the user wrote.
    pub user: Style,
    pub added: Style,
    pub removed: Style,
    pub selection: Style,
    pub markdown: MarkdownStyle,
    /// Whether links are marked, so that the terminal can open them.
    pub links: bool,
}

impl Theme {
    /// The colors for a background. This also sets how the Markdown crate colors code, for the whole process.
    #[must_use]
    pub fn new(background: Background) -> Self {
        let light = background == Background::Light;
        // The syntax theme is a dark one. On a light background its colors are mapped to those of the terminal.
        set_polarity_safe_syntax(light);
        let pick = |dark, on_light| Rgb(if light { on_light } else { dark });
        let dim = pick(0x0087_8d9d, 0x006a_7080);
        let accent = pick(0x007a_a2f7, 0x0026_59c4);
        let code = pick(0x007d_cfff, 0x0000_6a86);
        let heading = pick(0x00bb_9af7, 0x0078_3cc0);
        let good = pick(0x009e_ce6a, 0x003a_7d18);
        let bad = pick(0x00f7_768e, 0x00c0_2a45);
        let bold = anstyle::Style::new().effects(Effects::BOLD);
        let quiet = dim.markdown();
        // The renderer leaves out what is hidden.
        let hidden = anstyle::Style::new().effects(Effects::HIDDEN);
        let markdown = MarkdownStyle {
            heading_inner: [heading.markdown().effects(Effects::BOLD); 6],
            heading_outer: [hidden; 6],
            strong_inner: bold,
            strong_outer: hidden,
            emphasis_inner: anstyle::Style::new().effects(Effects::ITALIC),
            emphasis_outer: hidden,
            strikethrough_inner: anstyle::Style::new().effects(Effects::STRIKETHROUGH),
            strikethrough_outer: hidden,
            inline_code_inner: code.markdown(),
            inline_code_outer: hidden,
            blockquote_outer: quiet,
            task_checked: good.markdown(),
            task_unchecked: quiet,
            list_item: quiet,
            rule: quiet,
            link_outer: quiet,
            link_text: accent.markdown().effects(Effects::UNDERLINE),
            link_url: quiet,
            link_title: quiet,
            code_outer: hidden,
            code_language: hidden,
            code_untagged: code.markdown(),
            code_background: anstyle::Style::new(),
            table_outer: hidden,
            text: anstyle::Style::new(),
            math: code.markdown(),
        };
        let selection = pick(0x0036_4a82, 0x00b7_cdf5).background();
        Self {
            dim: dim.text(),
            accent: accent.text(),
            good: good.text(),
            bad: bad.text(),
            warning: pick(0x00e0_af68, 0x0095_5f00).text(),
            user: pick(0x0029_2e42, 0x00e8_ebf2).background(),
            added: pick(0x001f_3a2c, 0x00d9_f2dc).background(),
            removed: pick(0x0042_2430, 0x00fb_dfe2).background(),
            selection: if selection.bg.is_some() { selection } else { Style::new().add_modifier(Modifier::REVERSED) },
            markdown,
            links: false,
        }
    }
}

/// `0xRRGGBB`
#[derive(Clone, Copy)]
struct Rgb(u32);

impl Rgb {
    fn channels(self) -> RgbColor {
        let [_, r, g, b] = self.0.to_be_bytes();
        RgbColor(r, g, b)
    }

    fn adapted(self) -> Option<anstyle::Color> {
        let rgb = self.channels();
        match get_color_level() {
            ColorLevel::TrueColor => Some(rgb.into()),
            ColorLevel::Ansi256 => Some(anstyle_lossy::rgb_to_xterm(rgb).into()),
            // Sixteen colors belong to the theme of the terminal, which already fits its background.
            ColorLevel::Basic => Some(anstyle_lossy::rgb_to_ansi(rgb, anstyle_lossy::palette::DEFAULT).into()),
            ColorLevel::None => None,
        }
    }

    fn markdown(self) -> anstyle::Style {
        anstyle::Style::new().fg_color(self.adapted())
    }

    fn text(self) -> Style {
        self.adapted().map_or_else(Style::new, |c| Style::new().fg(color(c)))
    }

    /// A tint needs more than sixteen colors, or text on it may become unreadable.
    fn background(self) -> Style {
        match self.adapted() {
            Some(c) if get_color_level().has_256() => Style::new().bg(color(c)),
            _ => Style::new(),
        }
    }
}

pub(crate) fn color(c: anstyle::Color) -> Color {
    match c {
        anstyle::Color::Rgb(RgbColor(r, g, b)) => Color::Rgb(r, g, b),
        anstyle::Color::Ansi256(c) => Color::Indexed(c.index()),
        anstyle::Color::Ansi(c) => Color::Indexed(anstyle::Ansi256Color::from_ansi(c).index()),
    }
}

/// The syntax definitions. The first call takes a moment, so a host may make it early on another thread.
pub fn syntax() -> &'static Syntect {
    static SYNTAX: OnceLock<Syntect> = OnceLock::new();
    SYNTAX.get_or_init(|| Syntect::new(include_bytes!("../assets/tokyo-night.tmTheme")))
}
