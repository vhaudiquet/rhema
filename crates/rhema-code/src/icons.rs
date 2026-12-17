//! The UI's glyphs: one place for every icon it draws, in two
//! flavors, plain Unicode that renders in any terminal font, and Nerd
//! Font glyphs for users who carry the font. Nothing else in the tree
//! hardcodes an icon.

/// The icon set the footer draws with.
#[derive(Debug, Clone, Copy)]
pub struct Icons {
    /// The thinking-effort badge.
    pub thinking: &'static str,
    /// The context gauge for a fill fraction in `0.0..=1.0`.
    pub context: fn(fraction: f64) -> &'static str,
    /// The current-folder badge.
    pub folder: &'static str,
    /// The subscription-allowance badge.
    pub allowance: &'static str,
    /// The settings badge.
    pub settings: &'static str,
    /// The subagent badge, a delegated worker's line.
    pub subagent: &'static str,
    /// The jobs badge, a background shell's line.
    pub jobs: &'static str,
    /// The vision badge, a model that accepts image input.
    pub vision: &'static str,
    /// The sandbox badge, where the session's `bash` runs.
    pub sandbox: &'static str,
    /// The read badge, a shell command's read files.
    pub read: &'static str,
    /// The write badge, a shell command's written files.
    pub write: &'static str,
    /// The edit badge, a shell command's edited files.
    pub edit: &'static str,
    /// The remove badge, a shell command's removed files.
    pub remove: &'static str,
    /// The transfer badge, copied, moved, or linked files.
    pub transfer: &'static str,
    /// The network badge, downloads, uploads, and connections.
    pub network: &'static str,
    /// The browse badge, a page fetched for reading rather than saved.
    pub browse: &'static str,
    /// The script badge, web code piped into an interpreter and run.
    pub script: &'static str,
    /// The screenshot badge, a headless browser's page capture.
    pub screenshot: &'static str,
    /// The run badge, shell effects with no file target.
    pub run: &'static str,
    /// The git badge, repository actions.
    pub git: &'static str,
    /// The search badge, web searches.
    pub search: &'static str,
    /// The grep badge, content searches across files.
    pub grep: &'static str,
    /// The directory badge, shell commands that list or traverse files.
    pub directory: &'static str,
    /// The zoom badge, zooming into older messages.
    pub zoom: &'static str,
}

/// The plain set: every glyph renders in any terminal font. The thinking
/// badge is the typographic asterism, a break for reflection; the folder
/// badge is an open tray; the allowance badge the generic currency mark;
/// the settings badge a gear pinned to its text presentation so it never
/// arrives as color emoji; the vision badge the fisheye, an eye any font
/// draws; the sandbox badge a square held in a square, the box bash runs
/// in. The subagent badge is the delegation sign: `@`, work handed to
/// another. The tool badges are a lined page for reads, a boxed plus for
/// writes, a pencil for edits, a circled cross for removals, an arrow for
/// moves, a down arrow for the network, a house for page browses, parallel lines for piped scripts, a chevron for plain runs, a branch
/// fork for git, a lens for web searches, an almost-equal for content
/// matches, a blank rectangle for listings, and a circled plus for
/// zooms.
pub const UNICODE: Icons = Icons {
    thinking: "⁂",
    context: unicode_gauge,
    folder: "❐",
    allowance: "¤",
    settings: "\u{2699}\u{fe0e}",
    subagent: "@",
    jobs: "▶",
    vision: "◉",
    sandbox: "▣",
    read: "▤",
    write: "⊞",
    edit: "✎",
    remove: "⊗",
    transfer: "→",
    network: "↧",
    browse: "⌂",
    script: "≡",
    screenshot: "▣",
    run: "❯",
    git: "⑂",
    search: "⌕",
    grep: "≈",
    directory: "▭",
    zoom: "⊕",
};

/// The Nerd Font set: FontAwesome lightbulb, database, folder, credit
/// card, eye, and cube, needs a patched font installed, or the badges
/// read as tofu. Every glyph sits in a range the Nerd Fonts v3 patches
/// carry: the FA core block (F000-F385) and the Material Design block
/// (F0001-F1AF0). The subagent badge is Material's beta sign (F00A1),
/// present since Nerd Fonts v2.3.0; the old `nf-mdi-*` names and their
/// F500-FD46 codepoints are the ones v3 dropped. The tool badges are
/// Material's file-document, file-plus, pencil, trash-can, file-move,
/// download, web, script-text, console, git, magnify, folder, and magnify-plus glyphs.
pub const NERD: Icons = Icons {
    thinking: "\u{f0eb}",
    context: nerd_gauge,
    folder: "\u{f07b}",
    allowance: "\u{f09d}",
    settings: "\u{f013}",
    subagent: "\u{f00a1}",
    jobs: "\u{f04b}",
    vision: "\u{f06e}",
    sandbox: "\u{f1b2}",
    read: "\u{f0219}",
    write: "\u{f0752}",
    edit: "\u{f03eb}",
    remove: "\u{f0a79}",
    transfer: "\u{f0ab9}",
    network: "\u{f01da}",
    browse: "\u{f059f}",
    script: "\u{f0bc2}",
    screenshot: "\u{f268}",
    run: "\u{f018d}",
    git: "\u{f02a2}",
    search: "\u{f0349}",
    grep: "\u{eb7e}",
    directory: "\u{f024b}",
    zoom: "\u{f034b}",
};

/// Which flavor the footer draws with. Nerd is the default: the
/// footer's glyphs are picked for it. The choice is the user's, made
/// by eye at the onboarding's Icons step (both sets drawn side by
/// side, a flavor whose glyphs read as tofu says so on the spot) and
/// revisited in `/settings`; nothing here guesses at the terminal's
/// font, which no terminal reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Flavor {
    /// Plain Unicode; renders everywhere.
    Unicode,
    /// Nerd Font glyphs.
    #[default]
    Nerd,
}

impl Flavor {
    /// Both flavors, onboarding row order: Nerd first, the default the
    /// wizard opens on, Unicode the fallback beneath it.
    pub const ALL: &'static [Flavor] = &[Flavor::Nerd, Flavor::Unicode];

    /// Parses a flavor name; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "unicode" => Some(Self::Unicode),
            "nerd" => Some(Self::Nerd),
            _ => None,
        }
    }

    /// The icon set this flavor draws with.
    pub fn set(self) -> &'static Icons {
        match self {
            Self::Unicode => &UNICODE,
            Self::Nerd => &NERD,
        }
    }
}

/// A quarter-stepped fill gauge: the glyph itself shows how full the
/// context window is, readable before the numbers are.
fn unicode_gauge(fraction: f64) -> &'static str {
    match fraction {
        // Garbage input reads as empty, never as an alarming full.
        f if !f.is_finite() || f < 0.25 => "◔",
        f if f < 0.5 => "◑",
        f if f < 0.75 => "◕",
        _ => "●",
    }
}

/// The database glyph, whatever the fill: Nerd Font glyphs do not ship a
/// fill family.
fn nerd_gauge(_fraction: f64) -> &'static str {
    "\u{f1c0}"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unicode_gauge_fills_in_quarters() {
        assert_eq!(unicode_gauge(0.0), "◔");
        assert_eq!(unicode_gauge(0.24), "◔");
        assert_eq!(unicode_gauge(0.25), "◑");
        assert_eq!(unicode_gauge(0.5), "◕");
        assert_eq!(unicode_gauge(0.9), "●");
        // Out-of-range fractions degrade to the emptiest glyph.
        assert_eq!(unicode_gauge(-1.0), "◔");
        assert_eq!(unicode_gauge(f64::NAN), "◔");
    }

    #[test]
    fn the_row_order_leads_with_the_default() {
        assert_eq!(Flavor::ALL, &[Flavor::Nerd, Flavor::Unicode]);
    }

    #[test]
    fn flavors_parse_and_resolve() {
        assert_eq!(Flavor::parse(" nerd "), Some(Flavor::Nerd));
        assert_eq!(Flavor::parse("emoji"), None);
        assert_eq!(Flavor::default(), Flavor::Nerd);
        assert_eq!(Flavor::parse("unicode"), Some(Flavor::Unicode));
        assert_eq!(Flavor::Nerd.set().thinking, "\u{f0eb}");
        assert_eq!(Flavor::Unicode.set().thinking, "⁂");
        // Both sets name the allowance with a money glyph…
        assert_eq!(Flavor::Unicode.set().allowance, "¤");
        assert_eq!(Flavor::Nerd.set().allowance, "\u{f09d}");
        // …and the settings screen with a gear.
        assert_eq!(Flavor::Unicode.set().settings, "\u{2699}\u{fe0e}");
        assert_eq!(Flavor::Nerd.set().settings, "\u{f013}");
        // The vision badge is an eye in both.
        assert_eq!(Flavor::Unicode.set().vision, "◉");
        assert_eq!(Flavor::Nerd.set().vision, "\u{f06e}");
        // The sandbox badge is a box in both.
        assert_eq!(Flavor::Unicode.set().sandbox, "▣");
        assert_eq!(Flavor::Nerd.set().sandbox, "\u{f1b2}");
        // The subagent badge is the Material beta sign in the MD block.
        assert_eq!(Flavor::Unicode.set().subagent, "@");
        assert_eq!(Flavor::Nerd.set().subagent, "\u{f00a1}");
        // The tool badges are set in both flavors.
        assert_eq!(Flavor::Unicode.set().read, "▤");
        assert_eq!(Flavor::Nerd.set().read, "\u{f0219}");
        assert_eq!(Flavor::Unicode.set().write, "⊞");
        assert_eq!(Flavor::Nerd.set().write, "\u{f0752}");
        assert_eq!(Flavor::Unicode.set().edit, "✎");
        assert_eq!(Flavor::Nerd.set().edit, "\u{f03eb}");
        assert_eq!(Flavor::Unicode.set().remove, "⊗");
        assert_eq!(Flavor::Nerd.set().remove, "\u{f0a79}");
        assert_eq!(Flavor::Unicode.set().transfer, "→");
        assert_eq!(Flavor::Nerd.set().transfer, "\u{f0ab9}");
        assert_eq!(Flavor::Unicode.set().network, "↧");
        assert_eq!(Flavor::Nerd.set().network, "\u{f01da}");
        assert_eq!(Flavor::Unicode.set().run, "❯");
        assert_eq!(Flavor::Nerd.set().run, "\u{f018d}");
        assert_eq!(Flavor::Unicode.set().git, "⑂");
        assert_eq!(Flavor::Nerd.set().git, "\u{f02a2}");
        assert_eq!(Flavor::Unicode.set().search, "⌕");
        assert_eq!(Flavor::Nerd.set().search, "\u{f0349}");
        assert_eq!(Flavor::Unicode.set().grep, "≈");
        assert_eq!(Flavor::Nerd.set().grep, "\u{eb7e}");
        assert_eq!(Flavor::Unicode.set().directory, "▭");
        assert_eq!(Flavor::Nerd.set().directory, "\u{f024b}");
        assert_eq!(Flavor::Unicode.set().zoom, "⊕");
        assert_eq!(Flavor::Nerd.set().zoom, "\u{f034b}");
    }
}
