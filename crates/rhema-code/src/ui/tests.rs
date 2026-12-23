//! The ui module's tests: every renderer runs against a `TestBackend`
//! frame and asserts on the drawn cells.

use super::footer::footer_model;
use super::settings::usage_k;
use super::*;
use crate::palette::DARK;
use crate::screens::{
    CatalogModel, CurrentModel, ModelPicker, PickerScreen, ProviderUsage, ProviderUsageStatus,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::{Terminal, backend::TestBackend};
use rhema_provider::ModelCard;
use std::collections::{BTreeMap, BTreeSet};

/// The page's text alone, the frame and sidebar cut away and the
/// lines joined, so a phrase the page wraps can be matched whole.
/// The sidebar takes the first 21 cells (border and its 20) and the
/// page pads 3 more.
fn page_text(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.chars()
                .skip(24)
                .collect::<String>()
                .trim_end_matches(['│', ' '])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn model(id: &str) -> ModelCard {
    ModelCard {
        id: id.to_owned(),
        display_name: id.to_owned(),
        description: String::new(),
        input_token_limit: None,
        output_token_limit: None,
        supports_vision: None,
        supports_chat: true,
        pricing: None,
        family: None,
        release_date: None,
        reasoning_levels: Vec::new(),
    }
}

/// The bubble is the drawn frame on every terminal, and it carries no
/// background: the cells stay on the page's ground, so nothing bleeds
/// around it, `background: native` keeps the terminal's own ground
/// inside it, and the protocol card, when the terminal takes one,
/// backs the frame instead of replacing it. The geometry rides along
/// for the runner's card.
#[test]
fn the_bubble_is_a_backgroundless_frame_with_its_geometry() {
    let (rows, geometry) = super::pane::render_user("hi", &[], &[], &DARK, 40);
    let geometry = geometry.expect("the bubble reports its geometry");
    assert_eq!(rows.len(), 3, "cap, body, foot: {rows:?}");
    assert_eq!(geometry.rows, 3);
    // "hi" plus one pad cell a side and the two `│` glyphs.
    assert_eq!(geometry.width, 6);
    assert_eq!(geometry.left, 34);
    let text: String = rows
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains('╭'), "the drawn frame: {text}");
    assert!(text.contains('│'), "the drawn frame: {text}");
    assert!(text.contains("hi"), "{text}");
    // No cell carries a background: the frame is ink on the page.
    for row in &rows {
        for span in &row.spans {
            assert_eq!(
                span.style.bg,
                None,
                "no background on {:?}",
                span.content.as_ref()
            );
        }
    }
}

/// The panel's frame reads on either ground, and the title never
/// inherits the border's dim ink: on a native ground the frame lifts to
/// the readable token because there is no panel fill behind it.
#[test]
fn the_panel_frame_and_title_read_on_both_grounds() {
    let inks = |theme: &crate::palette::Theme| {
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(super::chrome::panel(Some("Welcome"), theme), frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let x = (0..40)
            .find(|&x| buffer[(x, 0)].symbol() == "W")
            .expect("the title starts on the top border");
        (
            buffer[(x, 0)].style().fg.expect("the title has ink"),
            buffer[(0, 1)].style().fg.expect("the frame has ink"),
        )
    };
    assert_eq!(inks(&DARK), (DARK.text, DARK.border_strong));
    let native = DARK.painted(crate::palette::Background::Native);
    assert_eq!(inks(&native), (DARK.text, DARK.text3));
}

/// The add dialog carries its own frame and title ink, so the title
/// never takes the dim border fg and the box reads on either ground.
/// The backdrop loses brightness but keeps its glyphs: a terminal has
/// no pixels to blur, so the modal haze is a contrast fade.
#[test]
fn the_modal_backdrop_fades_the_page_but_keeps_its_glyphs() {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
    buffer[(0, 0)]
        .set_symbol("S")
        .set_fg(Color::Rgb(0xEE, 0xF3, 0xF1));
    super::chrome::dim_backdrop(&mut buffer, &DARK);
    assert_eq!(buffer[(0, 0)].symbol(), "S", "the glyph survives the fade");
    let Color::Rgb(r, g, b) = buffer[(0, 0)].fg else {
        panic!("the theme's ink is RGB");
    };
    assert!(
        r < 0xEE && g < 0xF3 && b < 0xF1,
        "the page's ink dims toward the canvas"
    );
    assert!(r > 0x0A, "the page still reads behind the dialog");
}

/// Opening a settings dialog runs the fade over the page, not just the
/// dialog's own box.
#[test]
fn a_settings_dialog_fades_the_page_behind_it() {
    let ink = |dialog: bool| {
        let mut settings = crate::screens::SettingsScreen::new();
        if dialog {
            settings.dialog = Some(crate::screens::AddInstanceDialog::new(&settings.stored));
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut Vec::new(),
                    false,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (x, y) = (0..16)
            .find_map(|y| {
                let row: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
                row.find("Settings").map(|x| (x as u16, y))
            })
            .expect("the sidebar heading draws");
        buffer[(x, y)].style().fg.expect("the heading has ink")
    };
    let plain = ink(false);
    let hazed = ink(true);
    let brightness = |color: Color| {
        let Color::Rgb(r, g, b) = color else {
            panic!("the theme's ink is RGB");
        };
        r as u32 + g as u32 + b as u32
    };
    assert!(
        brightness(hazed) < brightness(plain),
        "the page sits back under the dialog: {plain:?} -> {hazed:?}"
    );
}

#[test]
fn the_add_dialog_frame_and_title_read_on_both_grounds() {
    let inks = |theme: &crate::palette::Theme| {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.dialog = Some(crate::screens::AddInstanceDialog::new(&settings.stored));
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    theme,
                    &crate::icons::UNICODE,
                    &mut Vec::new(),
                    false,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let y = (0..16)
            .find(|&y| {
                (0..80)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .contains("Add a login")
            })
            .expect("the dialog title draws");
        let x = (0..80)
            .find(|&x| buffer[(x, y)].symbol() == "A")
            .expect("the title starts after the border");
        let corner = (0..80)
            .find(|&x| buffer[(x, y)].symbol() == "╭")
            .expect("the frame starts on the title row");
        (
            buffer[(x, y)].style().fg.expect("the title has ink"),
            buffer[(corner, y)].style().fg.expect("the frame has ink"),
        )
    };
    assert_eq!(inks(&DARK), (DARK.text, DARK.text3));
    let native = DARK.painted(crate::palette::Background::Native);
    assert_eq!(inks(&native), (DARK.text, DARK.text3));
}

#[test]
fn the_picker_row_badges_only_the_capabilities_a_model_declares() {
    let mut card = model("m");
    let row_text = |card: &ModelCard| {
        super::model_picker::model_row("google", card, &crate::icons::UNICODE, &DARK, 80)
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect::<String>()
    };
    // A text-only model wears nothing, and neither does one nobody
    // described: the column badges what is there, it does not grade.
    assert!(!row_text(&card).contains('◉'), "{}", row_text(&card));

    card.supports_vision = Some(true);
    assert!(row_text(&card).contains('◉'), "{}", row_text(&card));

    card.supports_vision = Some(false);
    assert!(!row_text(&card).contains('◉'), "{}", row_text(&card));
}

/// The Appearance page's toggles share the settings pages' label
/// column, so their values line up with the fields elsewhere.
#[test]
fn the_appearance_labels_keep_a_gap_before_their_values() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Appearance;
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    // Five toggles render, all values one aligned column over; the
    // longest label (`Background`, ten cells) keeps a space before its
    // value instead of swallowing it.
    // The screen's own placeholder state, nerd icons, native
    // background, the terminal's own caret, is what renders here; the
    // opener overwrites it.
    let row = |label: &str, value: &str| format!("{:<18}{value}", label);
    assert!(text.contains(&row("Background", "Native")), "{text}");
    assert!(text.contains(&row("Colors", "Rhema")), "{text}");
    assert!(text.contains(&row("Dark mode", "Dark")), "{text}");
    assert!(text.contains(&row("Icons", "Nerd")), "{text}");
    assert!(text.contains(&row("Cursor", "Default")), "{text}");
    assert!(!text.contains("BackgroundNative"), "{text}");
}

/// The Appearance strip is the selector's result: it draws the real
/// surfaces under the reset row, and the caret, the icon set and the
/// rail it shows follow the toggles.
#[test]
fn the_appearance_strip_previews_the_caret_the_icons_and_the_rail() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Appearance;
    settings.cursor = crate::cursor::CursorStyle::Block;
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let mut draw = |settings: &crate::screens::SettingsScreen| {
        let mut drawn = None;
        terminal
            .draw(|frame| {
                drawn = Some(render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    true,
                ));
            })
            .unwrap();
        let drawn = drawn.expect("the frame drew");
        let buffer = terminal.backend().buffer();
        let rows = (0..40)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<String>>();
        // The cells as drawn, and the card pieces reported, for the
        // checks below.
        let cells = (0..40)
            .map(|y| (0..100).map(|x| buffer[(x, y)].clone()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        (rows, cells, drawn.card)
    };
    let (rows, grid, pieces) = draw(&settings);
    let row_of = |rows: &[String], needle: &str| {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("no row carries {needle:?}: {rows:#?}"))
    };
    let reset = row_of(&rows, "Reset to defaults");
    let prompt = row_of(&rows, "❯ add a regression test");
    assert!(prompt > reset, "the strip sits under the selector");
    // The input row closes on the frame's own column, not a cell short.
    let corner = rows[prompt - 1]
        .chars()
        .position(|c| c == '╮')
        .expect("the frame's top-right corner");
    assert_eq!(
        grid[prompt][corner].symbol(),
        "│",
        "the prompt row aligns with its frame: {}",
        rows[prompt]
    );
    // The bubble's card is reported to the graphics pass: the prompt
    // set's nine slices, the cap above the fill, the foot below it.
    let bubble = row_of(&rows, "fix the failing parser test");
    let piece = |sprite: u32| {
        pieces
            .iter()
            .find(|piece| piece.sprite == sprite)
            .unwrap_or_else(|| panic!("no piece for sprite {sprite}: {pieces:?}"))
    };
    let cap = piece(crate::term_image::Corner::TopLeft.sprite_id());
    let fill = piece(crate::term_image::Edge::Fill.sprite_id());
    let foot = piece(crate::term_image::Corner::BottomLeft.sprite_id());
    assert_eq!(
        fill.row as usize, bubble,
        "the fill covers the bubble's row: {pieces:?}"
    );
    assert_eq!(cap.row + 1, fill.row, "the cap sits above the fill");
    assert_eq!(foot.row, fill.row + fill.rows, "the foot closes the card");
    // The pieces land on the drawn frame's cells: same rows, same
    // columns.
    let cap_row = bubble - 1;
    let foot_row = bubble + 1;
    assert_eq!(cap.row as usize, cap_row);
    assert_eq!(foot.row as usize, foot_row);
    let column = |row: &str, glyph: char| row.chars().position(|c| c == glyph).unwrap() as u16;
    assert_eq!(column(&rows[cap_row], '╭'), cap.col);
    assert_eq!(column(&rows[foot_row], '╰'), foot.col);
    // Every corner anchors on the cell its arc draws, as in the
    // transcript: a misplaced piece would tint the wrong cells.
    for (sprite, glyph) in [
        (crate::term_image::Corner::TopLeft.sprite_id(), '╭'),
        (crate::term_image::Corner::TopRight.sprite_id(), '╮'),
        (crate::term_image::Corner::BottomLeft.sprite_id(), '╰'),
        (crate::term_image::Corner::BottomRight.sprite_id(), '╯'),
    ] {
        let piece = piece(sprite);
        assert_eq!(
            grid[piece.row as usize][piece.col as usize].symbol(),
            glyph.to_string(),
            "corner {sprite} sits on its glyph"
        );
    }
    assert!(
        rows[prompt].contains('█'),
        "the block caret shows: {}",
        rows[prompt]
    );
    let reply = row_of(&rows, "● The borrow");
    assert!(
        rows[reply].contains('▐'),
        "the scrollbar rail shows: {}",
        rows[reply]
    );
    // The real surfaces: the bubble frame, the shell call, the
    // response bullet, the input frame and the footer segments.
    for needle in ["╭", "cargo test -p rhema-code", "● ", "╰", "75k/4.2"] {
        row_of(&rows, needle);
    }
    // The rail clears with the toggle, and the default caret is the
    // thin neutral bar, not the block.
    settings.cursor = crate::cursor::CursorStyle::Default;
    settings.scrollbar = false;
    let (rows, ..) = draw(&settings);
    let prompt = row_of(&rows, "❯ add a regression test");
    assert!(!rows[prompt].contains('█'), "{}", rows[prompt]);
    let reply = row_of(&rows, "● The borrow");
    assert!(
        !rows[reply].contains('▐'),
        "the rail clears: {}",
        rows[reply]
    );
}

/// The Sandbox page marks itself experimental before its rows. The
/// backend choice is not a settled feature.
#[test]
fn the_sandbox_page_marks_itself_experimental() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Sandbox;
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(text.contains("Sandbox backends are experimental"), "{text}");
}

/// The Sandbox page's active mark closes the row, in the success
/// green; the workspace memory is not a page mark.
#[test]
fn the_sandbox_page_marks_active_in_green() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Sandbox;
    settings.sandbox_active = crate::args::SandboxChoice::Docker;
    settings.stored = rhema_config::Profile::default();
    settings.stored.sandbox = Some(rhema_config::SandboxSettings {
        kind: Some("docker".to_owned()),
        active: Some("dev".to_owned()),
        ..rhema_config::SandboxSettings::default()
    });
    settings.stored.place_sandbox_instance(
        "dev",
        rhema_config::SandboxInstance {
            kind: "docker".to_owned(),
            target: Some("rhema-dev".to_owned()),
            vm: None,
            bwrap: None,
        },
    );
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let row = rows
        .iter()
        .find(|row| row.contains("rhema-dev"))
        .expect("the instance row");
    assert!(row.contains("docker · rhema-dev"), "{row}");
    assert!(
        row.trim_end()
            .trim_end_matches('│')
            .trim_end()
            .ends_with("active"),
        "the state closes the row: {row}"
    );
    assert!(!rows.join("\n").contains("last used here"));
    let x = row.find("active").expect("the mark") as u16;
    let y = rows
        .iter()
        .position(|row| row.contains("rhema-dev"))
        .expect("the row's y") as u16;
    assert_eq!(
        terminal.backend().buffer()[(x, y)].fg,
        DARK.ok,
        "the active mark is the success green"
    );
}

/// Bubblewrap's add flow is a second page: the posture form, not a
/// pair of preset rows.
#[test]
fn the_sandbox_add_dialog_shows_the_bubblewrap_form() {
    let mut dialog = crate::screens::AddSandboxDialog::new();
    {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.section = SettingsSection::Sandbox;
        settings.sandbox_dialog = Some(crate::screens::AddSandboxDialog::new());
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        let lines: Vec<String> = (0..40)
            .map(|y| {
                (0..80)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let text = lines.join("\n");
        assert!(
            text.contains("Add a sandbox instance · experimental"),
            "{text}"
        );
        assert!(text.contains("ecrou"), "{text}");
        assert!(text.contains("named per workspace"), "{text}");
        assert!(text.contains("esc cancels"), "{text}");
        // The kind data and the footer have a blank line between them.
        let first = lines
            .iter()
            .position(|line| line.contains("namespaces, then choose"))
            .expect("the first kind row");
        let footer = lines
            .iter()
            .position(|line| line.contains("esc cancels"))
            .expect("the footer");
        assert_eq!(footer, first + 5, "{text}");
    }
    assert_eq!(
        dialog.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
        crate::screens::SandboxDialogAction::None
    );
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Sandbox;
    settings.sandbox_dialog = Some(dialog);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let lines: Vec<String> = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    assert!(
        text.contains("Add a sandbox instance · bubblewrap"),
        "{text}"
    );
    assert!(text.contains("host access"), "{text}");
    assert!(text.contains("read-only"), "{text}");
    assert!(text.contains("network"), "{text}");
    assert!(text.contains("on"), "{text}");
    assert!(text.contains("enter changes"), "{text}");
    assert!(text.contains("Ok adds"), "{text}");
    assert!(text.contains("esc back"), "{text}");
    assert!(text.contains("[ Ok ]"), "{text}");
    let button = lines
        .iter()
        .find(|line| line.contains("[ Ok ]"))
        .expect("the Ok button rendered");
    let x = button.chars().take_while(|c| *c != '[').count();
    assert_eq!(x, 37, "the button is centered in the dialog: {button:?}");
    // Parameter data, a gap, Ok, a gap, then the footer.
    let host = lines
        .iter()
        .position(|line| line.contains("host access"))
        .expect("the host row");
    let ok = lines
        .iter()
        .position(|line| line.contains("[ Ok ]"))
        .expect("the Ok row");
    let footer = lines
        .iter()
        .position(|line| line.contains("up/down choose"))
        .expect("the footer");
    assert_eq!(ok, host + 3, "{text}");
    assert_eq!(footer, host + 5, "{text}");
}

/// The sandbox instance removal confirm: the question says "this
/// instance", the answer is y over n.
#[test]
fn the_sandbox_confirm_asks_about_this_instance() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Sandbox;
    settings.sandbox_confirm = Some("dev".to_owned());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let lines: Vec<String> = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let text = lines.join("\n");
    assert!(text.contains(" Confirmation "), "{text}");
    assert!(
        text.contains("Are you sure you want to delete this instance?"),
        "{text}"
    );
    assert!(text.contains("y/n"), "{text}");
}

/// The provider removal confirm: titled, the question names the
/// instance, the answer is y over n, all over the dimmed page.
#[test]
fn the_instance_confirm_names_the_provider_and_its_answer() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.instance_confirm = Some("home".to_owned());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(text.contains(" Confirmation "), "{text}");
    assert!(
        text.contains("Are you sure you want to delete provider home?"),
        "{text}"
    );
    assert!(text.contains("y/n"), "{text}");
}

/// The web search provider's removal confirm: the same modal the
/// instance page uses, drawn so `d` does not leave the page looking
/// frozen while the confirm swallows the keys.
#[test]
fn the_websearch_confirm_names_the_provider_and_its_answer() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.websearch_confirm = Some("exa-work".to_owned());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(text.contains(" Confirmation "), "{text}");
    assert!(
        text.contains("Are you sure you want to delete provider exa-work?"),
        "{text}"
    );
    assert!(text.contains("y/n"), "{text}");
}

/// The profile's removal confirm: the same modal, naming the profile.
#[test]
fn the_profile_confirm_names_the_profile_and_its_answer() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = crate::screens::SettingsSection::Profiles;
    settings.profile_confirm = Some("work".to_owned());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(text.contains(" Confirmation "), "{text}");
    assert!(
        text.contains("Are you sure you want to delete profile work?"),
        "{text}"
    );
    assert!(text.contains("y/n"), "{text}");
}

/// The Update page: this build's row, the channel's latest with its
/// verdict, and the one install row, dim until a check earned it. The
/// check row is gone; the startup check, `/update` and `rhema update`
/// are how it is asked again, and the page says so.
#[test]
fn the_update_page_shows_the_versions_and_its_install_row() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Update;
    settings.update.check =
        crate::screens::UpdateCheck::Done(Ok(crate::update::current_version().to_owned()));
    let drawn = |settings: &crate::screens::SettingsScreen| {
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..40)
            .map(|y| {
                (0..80)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<String>()
    };
    let text = drawn(&settings);
    assert!(text.contains("Current"), "{text}");
    assert!(
        text.contains("up to date"),
        "the channel at this build is no update: {text}"
    );
    assert!(
        !text.contains("Check for updates"),
        "the page carries no check row: {text}"
    );
    assert!(text.contains("Update now"), "{text}");
    assert!(
        text.contains("/update asks again"),
        "the page names the way to ask again: {text}"
    );
    assert!(
        !text.contains("downloading and installing"),
        "an idle install says nothing: {text}"
    );

    // A newer release: the verdict flips, the ask-again hint goes, and
    // the install run's outcome renders under the row.
    settings.update.check = crate::screens::UpdateCheck::Done(Ok("99.0.0".to_owned()));
    settings.update.install = crate::screens::UpdateInstall::Running;
    let text = drawn(&settings);
    assert!(text.contains("update available"), "{text}");
    assert!(
        !text.contains("/update asks again"),
        "an available release needs no hint: {text}"
    );
    assert!(text.contains("downloading and installing"), "{text}");

    // A failed run names itself, not success.
    settings.update.install =
        crate::screens::UpdateInstall::Done(Err("checksum mismatch".to_owned()));
    let text = drawn(&settings);
    assert!(
        text.contains("the install failed: checksum mismatch"),
        "{text}"
    );
}

/// The Usage page's detailed split: the note that names the three
/// counts, the total, and the six rows as percentages of it.
#[test]
fn the_usage_page_shows_the_detailed_split() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Usage;
    settings.transcript = Some(rhema_transcript::TranscriptStats {
        requests: 10,
        viewed: 4,
        flushes: 1,
        input_tokens: 90_000,
        cached_input_tokens: 70_000,
        output_tokens: 10_000,
        log_bytes: 4_500,
        log_content: rhema_transcript::LogContent {
            tool_calls: 2_500,
            tool_results: 90_000,
            user_text: 800,
            assistant_text: 1_200,
        },
        usage: rhema_transcript::UsageBreakdown {
            system_prompt_tokens: 20_000,
            skills_tokens: 2_000,
            tool_calls_input_tokens: 30_000,
            tool_calls_output_tokens: 30_000,
            user_messages_tokens: 8_000,
            model_output_tokens: 10_000,
        },
        ..Default::default()
    });

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(84, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..84)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Detailed Session Usage"), "{text}");
    // The note names each of the three counts once, so the rows stay
    // three figures wide.
    assert!(
        page_text(&text).contains("what one request carried on average"),
        "{text}"
    );
    assert!(
        page_text(&text).contains("counted once at about four"),
        "{text}"
    );
    assert!(page_text(&text).contains("requests; 78% cached"), "{text}");
    // Every row carries all three counts, the total included.
    assert!(
        text.contains("10k sent \u{b7} ~94.5k log \u{b7} 100k billed"),
        "{text}"
    );
    assert!(
        text.contains("20% 2k sent \u{b7} no log \u{b7} 20k billed"),
        "{text}"
    );
    assert!(
        text.contains("2% 200 sent \u{b7} no log \u{b7} 2k billed"),
        "{text}"
    );
    assert!(
        text.contains("30% 3k sent \u{b7} ~2.5k log \u{b7} 30k billed"),
        "{text}"
    );
    assert!(
        text.contains("30% 3k sent \u{b7} ~90k log \u{b7} 30k billed"),
        "{text}"
    );
    assert!(
        text.contains("8% 800 sent \u{b7} ~800 log \u{b7} 8k billed"),
        "{text}"
    );
    assert!(
        text.contains("10% 1k sent \u{b7} ~1.2k log \u{b7} 10k billed"),
        "{text}"
    );
}

/// The Usage page's view schema: a bar of the block against the band,
/// then the cut, the digest count, and what the band holds. Each state
/// says what it is instead of drawing an empty bar.
#[test]
fn the_usage_page_shows_the_views_shape() {
    let draw = |settings: &crate::screens::SettingsScreen| {
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(84, 40)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..40)
            .map(|y| {
                (0..84)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Usage;
    settings.transcript = Some(rhema_transcript::TranscriptStats {
        requests: 10,
        pass_through: 1,
        viewed: 9,
        sections: 101,
        sectioned_messages: 1_397,
        log_messages: 1_859,
        block_bytes: 19_400,
        block_tokens: 4_850,
        band_bytes: 2_530_000,
        band_tokens: 632_500,
        tail_bytes: 6_400,
        tail_tokens: 1_600,
        ..Default::default()
    });
    let text = draw(&settings);
    // 19.4 KB of a 2.55 MB view is under one percent: the bar keeps a
    // cell for it and the label carries the figure.
    assert!(text.contains("0.8% block"), "{text}");
    assert!(text.contains('\u{2588}'), "the block's cells: {text}");
    assert!(text.contains('\u{2591}'), "the band's cells: {text}");
    assert!(
        text.contains("1397 of 1859 messages · 101 digests"),
        "{text}"
    );
    // The Band row wraps before its last word at 80 columns, the
    // sidebar taking its nineteen; the figure stays on the first line.
    assert!(
        text.contains("~632.5k carried whole · ~1.6k this"),
        "{text}"
    );
    // The counters spell the block in tokens too; the row wraps
    // between the word and the figure at this width.
    assert!(text.contains("~4.8k tokens"), "{text}");

    // Below the budget no block exists, so the page says where the log
    // went instead of drawing an empty bar.
    settings.transcript = Some(rhema_transcript::TranscriptStats {
        requests: 5,
        pass_through: 5,
        ..Default::default()
    });
    let text = draw(&settings);
    // The row wraps at the pane's width, so the note is matched in
    // pieces.
    assert!(
        page_text(&text).contains("under budget · 5 requests rode the log whole"),
        "{text}"
    );

    // The image cap below the byte budget: the request carried ten of
    // thirty-two images, and the page says so instead of claiming the
    // log rode whole.
    settings.transcript = Some(rhema_transcript::TranscriptStats {
        requests: 2,
        viewed: 2,
        view_images: 10,
        dropped_images: 22,
        ..Default::default()
    });
    let text = draw(&settings);
    assert!(
        page_text(&text).contains("under budget · 10 of 32 images in view"),
        "{text}"
    );

    settings.transcript = Some(rhema_transcript::TranscriptStats::default());
    let text = draw(&settings);
    assert!(text.contains("nothing measured yet"), "{text}");
}

/// The amounts scale: kilo past a thousand, mega past a million.
#[test]
fn usage_amounts_scale() {
    assert_eq!(usage_k(0), "0");
    assert_eq!(usage_k(999), "999");
    assert_eq!(usage_k(1_000), "1k");
    assert_eq!(usage_k(42_400), "42.4k");
    assert_eq!(usage_k(1_862_600), "1.9M");
    assert_eq!(usage_k(3_569_100), "3.6M");
}

/// The settings screen draws the whole sidebar with the selected
/// section marked, and the Providers page carries the live instance
/// list with its add row.
#[test]
fn the_settings_screen_draws_the_sidebar_and_the_page() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.profile = "personal".into();
    settings.stored.upsert_instance(
        "google",
        rhema_config::ProviderInstance {
            provider: "google".into(),
            api_key: Some("k".into()),
            secret_ref: None,
            base_url: None,
            api: None,
            upstream: None,
        },
    );
    settings.stored.provider = Some("google".into());
    settings.stored.instance = Some("google".into());

    let mut hits = Vec::new();
    // Tall enough that every grouped section fits: the scroll case has
    // its own test.
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    // The border is whole: no title breaks the top edge, and the
    // gear heads the sidebar instead.
    assert!(!rows[0].contains("settings"), "no border title: {text}");
    assert!(rows[0].trim().starts_with('╭'), "full border: {text}");
    assert!(text.contains("⚙"), "the gear heads the sidebar: {text}");
    assert!(text.contains("Settings"), "the sidebar heading: {text}");
    for section in settings.sections() {
        assert!(
            text.contains(section.label()),
            "{} sits in the sidebar: {text}",
            section.label()
        );
    }
    // The groups head their sections, in order.
    let mut last = 0;
    for group in ["Session", "Capabilities", "Interface", "System"] {
        let at = text.find(group).expect("the group heading draws");
        assert!(at > last, "{group} follows the group before it: {text}");
        last = at;
    }
    // The selected section is bold, and the sidebar carries no cursor:
    // the page's row is the screen's only one.
    let selected_y = rows
        .iter()
        .position(|row| {
            row.trim_start_matches('│')
                .trim_start()
                .starts_with("Providers")
        })
        .expect("the selected row draws");
    // Cells are one symbol each: a byte offset would miss on the
    // multi-byte border glyph.
    let provider_x = rows[selected_y].chars().take_while(|c| *c != 'P').count() as u16;
    assert!(
        terminal.backend().buffer()[(provider_x, selected_y as u16)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD),
        "the selection is bold: {text}"
    );
    let sidebar: String = rows
        .iter()
        .map(|row| row.chars().take(21).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!sidebar.contains('❯'), "no section cursor: {sidebar}");
    // The content pane opens with the section's own title over a
    // rule, aligned with the sidebar heading's row.
    let heading_row = rows.iter().find(|row| row.contains("⚙")).expect("gear row");
    assert!(
        heading_row.contains("Providers"),
        "the content titles beside the heading: {heading_row}"
    );
    let page = page_text(&text);
    assert!(!page.contains("Logins"), "no login heading: {page}");
    for label in ["Profile ", "Provider ", "Model "] {
        assert!(!page.contains(label), "no {label:?} field: {page}");
    }
    assert!(!page.contains("personal"), "no profile summary: {page}");
    assert!(page.contains("google (google)"), "the instance row: {page}");
    assert!(!page.contains(" active"), "no active mark: {page}");
    assert!(
        text.contains("+ Add a new instance..."),
        "the add row: {text}"
    );
    assert!(
        text.contains("d removes") && !text.contains("enter activates"),
        "the footer only advertises removal on the selected instance: {text}"
    );
    // Every sidebar row plus the instance and add rows are clickable.
    assert_eq!(
        hits.len(),
        settings.sections().len() + 2,
        "sidebar rows and the two page rows register: {hits:?}"
    );
}

#[test]
fn the_providers_page_shows_account_usage_for_every_login() {
    let loaded = |amount: &str, kind: &str| {
        ProviderUsageStatus::Loaded(Ok(Some(rhema_provider::Allowance {
            amount: amount.to_owned(),
            kind: kind.to_owned(),
        })))
    };
    let mut settings = crate::screens::SettingsScreen::new();
    for (name, provider, status) in [
        ("GLM Coding Plan", "zai", loaded("5h 53% wk 88%", "")),
        ("OpenCode Go", "opencode", loaded("5h 70% wk 0% mo 50%", "")),
        ("Mistral API", "mistral", loaded("€12.34", "")),
        ("OpenRouter", "openrouter", loaded("$4.12", "")),
        ("GitHub Copilot", "copilot", loaded("238/300", "premium")),
        ("Google", "google", ProviderUsageStatus::Loaded(Ok(None))),
        ("DeepSeek", "deepseek", ProviderUsageStatus::Loading),
        (
            "Anthropic",
            "anthropic",
            ProviderUsageStatus::Loaded(Err("offline".to_owned())),
        ),
    ] {
        settings.stored.upsert_instance(
            name,
            rhema_config::ProviderInstance {
                provider: provider.to_owned(),
                ..rhema_config::ProviderInstance::default()
            },
        );
        settings
            .provider_usage
            .insert(name.to_owned(), ProviderUsage { request: 1, status });
    }

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..120)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let page = page_text(&text);
    for expected in [
        "GLM Coding Plan (zai)",
        "Usage left 5h 53% wk 88%",
        "OpenCode Go (opencode)",
        "Usage left 5h 70% wk 0% mo 50%",
        "Mistral API (mistral)",
        "Usage left €12.34",
        "OpenRouter (openrouter)",
        "Usage left $4.12",
        "GitHub Copilot (copilot)",
        "Usage left 238/300 premium",
        "Google (google)",
        "Usage left not reported",
        "DeepSeek (deepseek)",
        "Usage left loading…",
        "Anthropic (anthropic)",
        "Usage left fetch failed · offline",
    ] {
        assert!(page.contains(expected), "missing {expected:?}: {page}");
    }
    assert_eq!(
        hits.iter()
            .filter(|(_, hit)| matches!(hit, crate::app::SettingsHit::PageRow(_)))
            .count(),
        9,
        "usage detail lines do not add click targets: {hits:?}"
    );
}

#[test]
fn low_provider_usage_numbers_use_the_error_color() {
    fn usage_line(page: &[Line<'static>], name: &str) -> Line<'static> {
        let row = page
            .iter()
            .position(|line| line.to_string().contains(&format!("{name} (zai)")))
            .expect("the login row");
        page[row + 1].clone()
    }
    fn ink(line: &Line<'static>, number: &str) -> Color {
        line.spans
            .iter()
            .find(|span| span.content.trim() == number)
            .unwrap_or_else(|| panic!("missing {number:?} in {line:?}"))
            .style
            .fg
            .expect("the number has ink")
    }

    let mut settings = crate::screens::SettingsScreen::new();
    for (name, amount, kind) in [
        ("windows", "5h 70% wk 0% mo 50%", ""),
        ("percent-boundary", "5h 4.9% wk 5%", ""),
        ("low-dollars", "$1.99", ""),
        ("dollar-boundary", "$2.00", ""),
        ("requests", "238/300", "premium"),
    ] {
        settings.stored.upsert_instance(
            name,
            rhema_config::ProviderInstance {
                provider: "zai".to_owned(),
                ..rhema_config::ProviderInstance::default()
            },
        );
        settings.provider_usage.insert(
            name.to_owned(),
            ProviderUsage {
                request: 1,
                status: ProviderUsageStatus::Loaded(Ok(Some(rhema_provider::Allowance {
                    amount: amount.to_owned(),
                    kind: kind.to_owned(),
                }))),
            },
        );
    }
    let (page, ..) = crate::ui::settings::settings_page(&settings, &DARK, 120, None);

    let windows = usage_line(&page, "windows");
    assert!(windows.to_string().contains("Usage left"));
    assert_eq!(ink(&windows, "70%"), DARK.text);
    assert_eq!(ink(&windows, "0%"), DARK.error);
    assert_eq!(ink(&windows, "50%"), DARK.text);

    let percent = usage_line(&page, "percent-boundary");
    assert_eq!(ink(&percent, "4.9%"), DARK.error);
    assert_eq!(ink(&percent, "5%"), DARK.text);
    assert_eq!(ink(&usage_line(&page, "low-dollars"), "$1.99"), DARK.error);
    assert_eq!(
        ink(&usage_line(&page, "dollar-boundary"), "$2.00"),
        DARK.text
    );
    assert_eq!(ink(&usage_line(&page, "requests"), "238/300"), DARK.text);
}

#[test]
fn a_provider_usage_error_is_one_bounded_paragraph() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.stored.upsert_instance(
        "OpenRouter",
        rhema_config::ProviderInstance {
            provider: "openrouter".to_owned(),
            ..rhema_config::ProviderInstance::default()
        },
    );
    settings.provider_usage.insert(
        "OpenRouter".to_owned(),
        ProviderUsage {
            request: 1,
            status: ProviderUsageStatus::Loaded(Err(format!(
                "first line\nsecond line \u{1b}[31m{}",
                "x".repeat(500)
            ))),
        },
    );
    let (page, ..) = crate::ui::settings::settings_page(&settings, &DARK, 40, None);
    let text = |line: &ratatui::text::Line| line.to_string();
    let name = page
        .iter()
        .position(|line| text(line).contains("OpenRouter (openrouter)"))
        .unwrap();
    let add = page
        .iter()
        .position(|line| text(line).contains("+ Add a new instance"))
        .unwrap();
    let detail = &page[name + 1..add];
    assert!(detail.len() <= 5, "the error stays bounded: {detail:?}");
    assert!(detail.iter().all(|line| !text(line).contains('\n')));
    let flattened = detail.iter().map(text).collect::<Vec<_>>().join(" ");
    let flattened = flattened.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flattened.contains("Usage left fetch failed · first line second line"),
        "{flattened}"
    );
    assert!(!flattened.chars().any(char::is_control));
    assert!(text(detail.last().unwrap()).ends_with('…'));
}

#[test]
fn a_short_providers_page_keeps_the_selected_usage_in_view() {
    let mut settings = crate::screens::SettingsScreen::new();
    for name in ["first", "second"] {
        settings.stored.upsert_instance(
            name,
            rhema_config::ProviderInstance {
                provider: "zai".to_owned(),
                ..rhema_config::ProviderInstance::default()
            },
        );
        settings.provider_usage.insert(
            name.to_owned(),
            ProviderUsage {
                request: 1,
                status: ProviderUsageStatus::Loaded(Ok(Some(rhema_provider::Allowance {
                    amount: "5h 53% wk 88%".to_owned(),
                    kind: String::new(),
                }))),
            },
        );
    }
    settings.row = 1;
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 10)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..10)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let name_row = rows
        .iter()
        .position(|row| row.contains("second (zai)"))
        .expect("the selected login stays visible");
    assert!(
        rows.iter()
            .any(|row| row.contains("Usage left 5h 53% wk 88%")),
        "its usage line stays visible too: {rows:?}"
    );
    let name_hit = hits
        .iter()
        .find(|(_, hit)| *hit == crate::app::SettingsHit::PageRow(1))
        .expect("the selected login is clickable");
    assert_eq!(name_hit.0.y as usize, name_row);
    assert!(
        hits.iter().all(|(rect, hit)| {
            !matches!(hit, crate::app::SettingsHit::PageRow(_)) || rect.y as usize != name_row + 1
        }),
        "the usage detail is not a separate page-row click target: {hits:?}"
    );
}

/// A short sidebar scrolls to its selection instead of clipping it,
/// and keeps the heading and rule pinned above the list.
#[test]
fn the_sidebar_scrolls_to_the_selected_section() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::About);
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut Vec::new(),
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..14)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    // The sidebar's own column, past the border and before the page.
    let sidebar: String = rows
        .iter()
        .map(|row| row.chars().take(21).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(sidebar.contains('⚙'), "the heading stays pinned: {text}");
    assert!(
        sidebar.contains("System"),
        "the selected section's group rides along: {text}"
    );
    assert!(
        sidebar.contains("About"),
        "the selection scrolls into view: {text}"
    );
    assert!(
        !sidebar.contains("Providers"),
        "the list scrolled past the top: {text}"
    );
}

/// A narrow screen folds the sidebar away and gives the page its
/// width: the page title still names the section.
#[test]
fn a_narrow_settings_screen_folds_the_sidebar_away() {
    let settings = crate::screens::SettingsScreen::new();
    let mut terminal = Terminal::new(TestBackend::new(50, 20)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut Vec::new(),
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..20)
        .map(|y| {
            (0..50)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    assert!(!text.contains('⚙'), "no sidebar: {text}");
    let title = rows
        .iter()
        .find(|row| row.contains("Providers"))
        .expect("the page title draws");
    assert_eq!(
        title.chars().take_while(|c| *c != 'P').count(),
        4,
        "the page starts at the border plus its padding: {title}"
    );
}

/// One state vocabulary: each state has one word and one tone, so a
/// switch reads the same wherever it is drawn.
#[test]
fn the_row_states_speak_one_vocabulary() {
    use crate::ui::settings::{RowState, row_state};
    let cases = [
        (RowState::On, "on", DARK.ok),
        (RowState::Active, "active", DARK.ok),
        (RowState::Off, "off", DARK.text3),
        (RowState::Default, "default", DARK.text3),
        (RowState::Muted, "muted", DARK.text3),
        (RowState::NoKey, "no key", DARK.warn),
    ];
    for (state, label, tone) in cases {
        let span = row_state(state, &DARK);
        assert_eq!(span.content, label);
        assert_eq!(span.style.fg, Some(tone), "{label}");
    }
}

/// The Sandbox row speaks the state vocabulary and draws no dot; the
/// selected row is one lit line, its wrapped description included in
/// the hit but not in the fill.
#[test]
fn the_sandbox_row_marks_active_with_the_state_word() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Sandbox;
    settings.sandbox_active = crate::args::SandboxChoice::Docker;
    settings.stored = rhema_config::Profile::default();
    settings.stored.sandbox = Some(rhema_config::SandboxSettings {
        kind: Some("docker".to_owned()),
        active: Some("dev".to_owned()),
        ..rhema_config::SandboxSettings::default()
    });
    settings.stored.place_sandbox_instance(
        "dev",
        rhema_config::SandboxInstance {
            kind: "docker".to_owned(),
            target: Some("rhema-dev".to_owned()),
            vm: None,
            bwrap: None,
        },
    );
    settings.row = settings
        .sandbox_rows()
        .iter()
        .position(|row| row.name == "dev")
        .expect("the dev row");
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let y = rows
        .iter()
        .position(|row| row.contains("rhema-dev"))
        .expect("the instance row");
    assert!(rows[y].contains("docker · rhema-dev"), "{}", rows[y]);
    assert!(
        rows[y]
            .trim_end()
            .trim_end_matches('│')
            .trim_end()
            .ends_with("active"),
        "the state closes the row: {}",
        rows[y]
    );
    assert!(
        !rows[y].contains('●') && !rows[y].contains('○'),
        "no state dot: {}",
        rows[y]
    );
    let filled =
        |y: usize| (0..80).any(|x| terminal.backend().buffer()[(x, y as u16)].bg == DARK.elevated);
    assert!(filled(y), "the row is lit");
    if rows.get(y + 1).is_some_and(|row| row.contains("allows")) {
        assert!(!filled(y + 1), "the description is not a second lit row");
    }
}

/// The Subagents page draws the cap and default-model rows and
/// registers one click target per row.
#[test]
fn the_subagents_page_lists_the_cap_and_the_default_model() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Subagents;
    settings.stored.subagent_model = Some("opencode-go/deepseek-v4.1-flash".into());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Maximum parallel subagents"), "{text}");
    assert!(text.contains("Default subagent model"), "{text}");
    assert!(text.contains("opencode-go/deepseek-v4.1-flash"), "{text}");
    assert!(!text.contains("Subagents run one generic prompt"), "{text}");
    let rows: Vec<crate::app::SettingsHit> = hits
        .iter()
        .filter_map(|(_, hit)| (*hit == crate::app::SettingsHit::PageRow(0)).then_some(*hit))
        .collect();
    assert_eq!(rows.len(), 1, "the cap row is one click target");
    assert!(
        hits.iter()
            .any(|(_, hit)| *hit == crate::app::SettingsHit::PageRow(1)),
        "the default-model row is a click target"
    );
}

/// The Subagents page's default-model picker draws the shared list
/// under the page heading, the "Same as the session model" row first.
#[test]
fn the_subagents_model_picker_lists_the_none_row_and_the_catalog() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Subagents;
    settings.subagent_model_picking = true;
    settings.model_picker = ModelPicker::new(vec![CatalogModel {
        provider: "google",
        instance: None,
        model: model("gemini-3.8-flash"),
    }])
    .with_none_label("Same as the session model");
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Same as the session model"), "{text}");
    assert!(text.contains("google/gemini-3.8-flash"), "{text}");
}

/// The cap row draws the width in force, and says `default` while the
/// settings name none: an untouched row still tells the number it runs
/// at.
#[test]
fn the_subagents_cap_row_draws_its_value_and_the_default_tag() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Subagents;
    let draw = |settings: &crate::screens::SettingsScreen| {
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let text = draw(&settings);
    assert!(
        text.contains("Maximum parallel subagents  4 default"),
        "an unset cap draws the framework's default and says so: {text}"
    );
    // A configured width replaces the default, and the tag goes: the
    // number is a setting now, not a fallback.
    settings.subagent_jobs = Some(9);
    let text = draw(&settings);
    assert!(
        text.contains("Maximum parallel subagents  9"),
        "the configured width draws: {text}"
    );
    assert!(
        !text.contains("9 default"),
        "the tag is the unset state's, not the value's: {text}"
    );
}

#[test]
fn the_skills_page_caps_the_description_and_dims_the_license() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Skills;
    settings.skills_global_dir = Some("/cfg".into());
    settings.skills_workspace_dir = "/w/.rhema/skills".into();
    settings.skills = vec![crate::screens::SkillRow {
        name: "wordy".into(),
        description: "Takes a long task and breaks it into pieces, reports each one \
             as it lands, and keeps a running summary so the parent can follow \
             along without waiting for the end of the whole run to conclude."
            .into(),
        license: Some("MIT License, Copyright (c) 2026 Someone Somewhere".into()),
        source: crate::screens::SkillSource::Workspace,
        enabled: true,
    }];

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..24)
        .map(|y| {
            (0..60)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let name_row = rows
        .iter()
        .position(|row| row.contains("wordy · workspace"))
        .expect("the name row renders");
    let name_col = rows[name_row]
        .char_indices()
        .position(|(_, ch)| ch == 'w')
        .expect("the name");
    let indent = |row: &String, col: usize| {
        row.chars()
            .skip(col.saturating_sub(4))
            .take(4)
            .all(char::is_whitespace)
    };
    let first = &rows[name_row + 1];
    let second = &rows[name_row + 2];
    let license = &rows[name_row + 3];
    let after = &rows[name_row + 4];
    assert!(indent(first, name_col), "the first row indents: {first:?}");
    assert!(
        indent(second, name_col),
        "the second row indents: {second:?}"
    );
    let prose_end = second.trim_end_matches(|ch: char| ch.is_whitespace() || ch == '│');
    assert!(
        prose_end.ends_with('…'),
        "the cap ends in an ellipsis: {second:?}"
    );
    assert!(
        !after.contains("whole run"),
        "the tail is dropped, no third row: {after:?}"
    );
    assert!(
        license.contains("MIT License"),
        "the license renders: {license:?}"
    );
    let dim = (0..60).any(|x| {
        terminal.backend().buffer()[(x, (name_row + 3) as u16)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::DIM)
    });
    assert!(dim, "the license renders dimmed: {license:?}");
}

/// The Profiles page lists the registry with its details and the
/// add row, one click target each.
#[test]
fn the_profiles_page_lists_the_registry_and_their_targets() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Profiles;
    settings.profiles = vec![
        crate::screens::ProfileRow {
            name: "personal".into(),
            provider: Some("google".into()),
            model: Some("gemini".into()),
            color: Some("#64C9A3".into()),
            usable: true,
            active: true,
        },
        crate::screens::ProfileRow {
            name: "work".into(),
            provider: None,
            model: None,
            color: None,
            usable: false,
            active: false,
        },
    ];

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Profiles"), "the page titles: {text}");
    // The rows split into columns: the backend keeps one cell, the
    // state another, so the two rows line up.
    let row = |name: &str| {
        text.lines()
            .find(|line| line.contains(&format!("● {name}")))
            .unwrap_or_else(|| panic!("no row for {name}: {text}"))
    };
    assert!(row("personal").contains("google/gemini"), "{text}");
    assert!(row("personal").contains("active"), "{text}");
    assert!(row("work").contains("no provider"), "{text}");
    assert!(row("work").contains("no key"), "{text}");
    // Display columns, not byte offsets: the selected row's marker is
    // one glyph wider than the unselected row's two spaces.
    let col = |line: &str, needle: &str| {
        let at = line.find(needle).expect("the state");
        line[..at].chars().count()
    };
    assert_eq!(
        col(row("personal"), "active"),
        col(row("work"), "no key"),
        "the state column holds for both rows: {text}"
    );
    assert!(text.contains("+ Add a profile..."), "the add row: {text}");
    assert!(
        text.contains("enter selects · c colors · d removes"),
        "the footer hints follow the selected profile: {text}"
    );
    // Every sidebar row plus the two profile rows and the add row.
    assert_eq!(
        hits.len(),
        settings.sections().len() + 3,
        "sidebar and page rows register: {hits:?}"
    );
}

/// The wizard renders its rail and the welcome body; off a
/// graphics terminal (as under TestBackend) the logo rect stays
/// clear and the wordmark stands in.
#[test]
fn the_wizard_renders_its_rail_and_welcome() {
    let wizard = crate::onboarding::OnboardingScreen::new(
        vec![crate::screens::SkillRow {
            name: "unslop".into(),
            description: "Remove AI patterns.".into(),
            license: Some("MIT License, Copyright (c) 2026 Lauren Tan".into()),
            source: crate::screens::SkillSource::Bundled,
            enabled: true,
        }],
        "personal".into(),
        rhema_config::Settings::default().profiles,
        false,
        rhema_config::Profile::default(),
    );
    let mut logo_rect = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            render_onboarding(
                frame,
                &wizard,
                &crate::icons::UNICODE,
                &DARK,
                &mut logo_rect,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let text: String = (0..30)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Rhema Code"), "the wordmark: {text}");
    assert!(text.contains("Welcome to rhema"), "the panel title: {text}");
    for step in crate::onboarding::OnboardingStep::ALL {
        assert!(
            text.contains(step.label()),
            "{} in the rail: {text}",
            step.label()
        );
    }
    assert!(text.contains("This step by step"), "{text}");
    assert!(text.contains("Press Enter"), "{text}");
    assert!(text.contains("later in /settings"));
    assert!(text.contains("works better with"), "{text}");
    assert!(text.contains("Ghostty"), "{text}");
    assert!(text.contains("libghostty"), "{text}");
    assert!(text.contains("nerd fonts"), "{text}");
    assert!(text.contains("Fira Code"), "{text}");
    assert!(text.contains("Nerd Font variant"), "{text}");
    assert!(text.contains("best experience"), "{text}");
    // The bold call to action sits below the advisory block, the last
    // sentence of the step.
    let advisory = text.find("best experience").unwrap();
    let cta = text.find("Press Enter").unwrap();
    assert!(advisory < cta, "{text}");
    assert!(
        !logo_rect.is_some(),
        "no graphics protocol under TestBackend: {logo_rect:?}"
    );
}

/// The Icons step draws both sets' badges in place, the one honest
/// test of the terminal's font: the nerd row carries the FA glyphs,
/// the unicode row the everywhere-safe ones.
#[test]
fn the_icons_step_draws_both_sets_in_place() {
    let mut wizard = crate::onboarding::OnboardingScreen::new(
        Vec::new(),
        "personal".into(),
        rhema_config::Settings::default().profiles,
        false,
        rhema_config::Profile::default(),
    );
    wizard.go(crate::onboarding::OnboardingStep::Icons);
    let mut logo_rect = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            render_onboarding(
                frame,
                &wizard,
                &crate::icons::NERD,
                &DARK,
                &mut logo_rect,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let text: String = (0..30)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Icons"), "{text}");
    assert!(text.contains("Nerd Font"), "{text}");
    assert!(text.contains("Unicode"), "{text}");
    // The nerd row draws the nerd set (the lightbulb), the unicode row
    // its asterism.
    assert!(text.contains('\u{f0eb}'), "the nerd preview: {text}");
    assert!(text.contains('\u{2042}'), "the unicode preview: {text}");
    // The advice, the step's whole reason: boxes mean install a nerd
    // font, Unicode is the fallback that renders anywhere.
    assert!(text.contains("read as boxes"), "{text}");
    assert!(text.contains("nerd font"), "{text}");
    assert!(text.contains("Unicode renders"), "{text}");
    // The names share one column and the previews start together, so
    // the eye compares sets, not indents.
    let x_of = |needle: &str| {
        for y in 0..30 {
            for x in 0..100 {
                if terminal.backend().buffer()[(x, y)].symbol() == needle {
                    return Some(x);
                }
            }
        }
        None
    };
    let nerd_x = x_of("\u{f0eb}").expect("the nerd preview on its row");
    let unicode_x = x_of("\u{2042}").expect("the unicode preview on its row");
    assert_eq!(nerd_x, unicode_x, "the previews align: {text}");
}

#[test]
fn the_skills_step_carries_the_license_line() {
    // The skills step carries the license line, dimmer than the
    // description (same tone, dim modifier).
    let mut wizard = crate::onboarding::OnboardingScreen::new(
        vec![crate::screens::SkillRow {
            name: "unslop".into(),
            description: "Remove AI patterns.".into(),
            license: Some("MIT License, Copyright (c) 2026 Lauren Tan".into()),
            source: crate::screens::SkillSource::Bundled,
            enabled: true,
        }],
        "personal".into(),
        rhema_config::Settings::default().profiles,
        false,
        rhema_config::Profile::default(),
    );
    wizard.go(crate::onboarding::OnboardingStep::Skills);
    let mut logo_rect = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| {
            render_onboarding(
                frame,
                &wizard,
                &crate::icons::UNICODE,
                &DARK,
                &mut logo_rect,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let text: String = (0..30)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("Lauren Tan"),
        "the license shows on the skills step: {text}"
    );
    let dim = (0..30).any(|y| {
        (0..100).any(|x| {
            terminal.backend().buffer()[(x, y)]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::DIM)
        })
    });
    assert!(dim, "the license renders dimmed: {text}");
}

/// The rail reads as progress, not a menu: passed steps carry a check,
/// the current one is a filled dot, and the ones ahead are hollow.
#[test]
fn the_rail_checks_passed_steps_and_marks_the_current_one() {
    let mut wizard = crate::onboarding::OnboardingScreen::new(
        Vec::new(),
        "personal".into(),
        rhema_config::Settings::default().profiles,
        false,
        rhema_config::Profile::default(),
    );
    wizard.go(crate::onboarding::OnboardingStep::Login);
    let mut logo_rect = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_onboarding(
                frame,
                &wizard,
                &crate::icons::UNICODE,
                &DARK,
                &mut logo_rect,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let text: String = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Step 3 of 8"), "{text}");
    assert!(text.contains("✓ Welcome"), "{text}");
    assert!(text.contains("✓ Profile"), "{text}");
    assert!(text.contains("● Provider"), "{text}");
    assert!(text.contains("○ Model"), "{text}");
    let rail: String = (0..24)
        .map(|y| {
            (0..26)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!rail.contains("❯"), "no cursor arrow in the rail: {rail}");
}

/// The wizard opens on the profile choice: the config's profiles with
/// their stored provider, the default marked, and the add row.
#[test]
fn the_wizard_s_profile_step_lists_the_registry_and_the_add_row() {
    let profiles = rhema_config::Settings::default().profiles;
    let mut wizard = crate::onboarding::OnboardingScreen::new(
        Vec::new(),
        "personal".into(),
        profiles,
        false,
        rhema_config::Profile::default(),
    );
    wizard.go(crate::onboarding::OnboardingStep::Profile);
    let mut logo_rect = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_onboarding(
                frame,
                &wizard,
                &crate::icons::UNICODE,
                &DARK,
                &mut logo_rect,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let text: String = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("The default profile"), "{text}");
    assert!(text.contains("personal"), "{text}");
    assert!(text.contains("work"), "{text}");
    assert!(text.contains("default"), "{text}");
    assert!(text.contains("+ Add a new profile..."), "{text}");
}

/// A page's rows render inside the pane the sidebar leaves: the
/// title, the rule, and the wrapped content.
#[test]
fn the_page_renders_its_title_and_rule() {
    let settings = crate::screens::SettingsScreen::new();

    let draw = |settings: &crate::screens::SettingsScreen| {
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let text = draw(&settings);
    assert!(
        text.contains("Providers"),
        "the opening page carries its title: {text}"
    );
    assert!(text.contains('─'), "the title sits over a rule: {text}");

    let mut settings = settings;
    settings.section = SettingsSection::About;
    let text = draw(&settings);
    assert!(
        text.contains("About"),
        "the section switch repaints the title: {text}"
    );
}

/// The About logo's cell rect, and the rows the page blanks for it:
/// directly below the heading, sized to the rows the fields spare,
/// one blank row of air under the image, and nothing when the page
/// has no room for a readable mark.
#[test]
fn the_about_logo_sits_below_the_heading() {
    let areas = crate::ui::settings::page_areas(Rect::new(0, 0, 100, 30));
    // 30 rows: 26 of content, 2 air, the header and its air row, a
    // 9-line body.
    let rect = crate::ui::settings::about_logo_in(&areas, SettingsSection::About, 9).unwrap();
    assert_eq!(rect.width, 16);
    assert_eq!(rect.height, 8);
    assert_eq!(rect.x, areas.content.x + 5, "left-aligned with the fields");
    assert_eq!(rect.y, areas.content.y + areas.top + 2);
    assert!(
        crate::ui::settings::about_logo_in(&areas, SettingsSection::Providers, 9).is_none(),
        "only the About page carries the logo"
    );
    // 22 rows: 18 of content and the same body leave 5 rows of mark.
    let tight = crate::ui::settings::page_areas(Rect::new(0, 0, 100, 22));
    let rect = crate::ui::settings::about_logo_in(&tight, SettingsSection::About, 9).unwrap();
    assert_eq!(rect.height, 5, "a short page shrinks the mark");
    // The measured page reserves the mark, then one row of air.
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::About;
    let (plain, ..) = crate::ui::settings::settings_page(&settings, &DARK, 72, None);
    let (page, ..) = crate::ui::settings::settings_page(&settings, &DARK, 72, Some(4));
    assert_eq!(
        page.len(),
        plain.len() + 4 + 1,
        "the blanked rows sit over the body"
    );
    assert_eq!(
        page[1].spans.len(),
        0,
        "the image rows render blank: the graphics pass fills them"
    );
    assert!(
        !page[plain.len() - 1].spans.is_empty(),
        "the fields survive under the mark"
    );
}

/// The add dialog opens on the categories, and a category opens its
/// provider list. Both levels register click targets.
#[test]
fn the_add_dialog_starts_with_categories_then_lists_providers() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.dialog = Some(crate::screens::AddInstanceDialog::new(&settings.stored));

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..18)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    assert!(text.contains("Add a login"), "the dialog title: {text}");
    assert!(
        text.contains("Subscriptions")
            && text.contains("API / Pay-as-you-go")
            && text.contains("Local/Custom"),
        "the category list renders: {text}"
    );
    assert!(
        !text.contains("Google Gemini"),
        "providers wait behind their category: {text}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.trim_end().ends_with(" providers")),
        "the category rows carry no count: {text}"
    );
    let category_hits = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, SettingsHit::DialogCategory(_)))
        .count();
    assert_eq!(
        category_hits,
        crate::screens::ProviderCategory::ALL.len(),
        "each category is clickable"
    );

    // Open the API category: its providers draw and register.
    settings.dialog.as_mut().unwrap().select_category_row(1);
    settings.dialog.as_mut().unwrap().choose_category();
    let mut hits = Vec::new();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..16)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let text = rows.join("\n");
    assert!(
        text.contains("Google Gemini") && text.contains("Anthropic"),
        "the provider list renders: {text}"
    );
    assert!(
        !text.contains("Local/Custom"),
        "the category list is behind the providers: {text}"
    );
    let provider_hits = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, SettingsHit::DialogProvider(_)))
        .count();
    assert_eq!(
        provider_hits,
        crate::screens::providers_in(crate::screens::ProviderCategory::Api).len(),
        "each provider is clickable"
    );
}

/// The selection must be visible: the highlighted row carries the
/// marker, the others do not.
#[test]
fn the_selected_picker_row_shows_the_marker() {
    let picker = PickerScreen::new(
        vec![model("model-a"), model("model-b")]
            .into_iter()
            .map(|model| CatalogModel {
                provider: "google",
                instance: None,
                model,
            })
            .collect(),
    );
    assert_eq!(picker.selected, 0);

    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| render_picker(frame, &picker, &crate::icons::UNICODE, &DARK))
        .unwrap();
    let rows: Vec<String> = (0..12)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let marker_row = rows.iter().find(|row| row.contains("❯ google/model-a"));
    assert!(marker_row.is_some(), "selected row is marked: {rows:?}");
    assert!(
        !rows.iter().any(|row| row.contains("❯ google/model-b")),
        "only the selected row is marked: {rows:?}"
    );
}

/// A provider whose fetch failed while others answered is named in
/// the footer: a missing catalog must not read as an empty one.
#[test]
fn the_footer_names_the_failed_providers() {
    let mut picker = PickerScreen::new(
        vec![model("model-a")]
            .into_iter()
            .map(|model| CatalogModel {
                provider: "google",
                instance: None,
                model,
            })
            .collect(),
    );
    picker.failed = vec!["openrouter"];

    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| render_picker(frame, &picker, &crate::icons::UNICODE, &DARK))
        .unwrap();
    let footer: String = (0..80)
        .map(|x| terminal.backend().buffer()[(x, 10)].symbol())
        .collect();
    assert!(footer.contains("no models from openrouter"), "{footer}");
}

/// A provider whose fetch timed out is painted as unavailable, in the
/// error color, next to the live catalogs.
#[test]
fn the_footer_paints_unavailable_providers_in_red() {
    let mut picker = PickerScreen::new(
        vec![model("model-a")]
            .into_iter()
            .map(|model| CatalogModel {
                provider: "google",
                instance: None,
                model,
            })
            .collect(),
    );
    picker.unavailable = vec!["llama-cpp"];

    let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
    terminal
        .draw(|frame| render_picker(frame, &picker, &crate::icons::UNICODE, &DARK))
        .unwrap();
    let footer: String = (0..100)
        .map(|x| terminal.backend().buffer()[(x, 10)].symbol())
        .collect();
    assert!(footer.contains("unavailable: llama-cpp"), "{footer}");
    let x = footer.find("unavailable").expect("the footer names it") as u16;
    assert_eq!(
        terminal.backend().buffer()[(x, 10)].style().fg,
        Some(DARK.error),
        "{footer}"
    );
}

/// A selection scrolled to the bottom of a long list must land on the
/// last model row, never on the footer row underneath the list.
#[test]
fn the_marker_never_lands_on_the_footer_row() {
    let models: Vec<CatalogModel> = (0..20)
        .map(|i| model(&format!("model-{i:02}")))
        .map(|model| CatalogModel {
            provider: "google",
            instance: None,
            model,
        })
        .collect();
    let mut picker = PickerScreen::new(models);
    picker.selected = 19;

    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| render_picker(frame, &picker, &crate::icons::UNICODE, &DARK))
        .unwrap();
    let rows: Vec<String> = (0..12)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("❯ google/model-19")),
        "the bottom selection is marked: {rows:?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("filter:") && row.contains("❯")),
        "the footer row never carries the marker: {rows:?}"
    );
}

/// Wide characters are two cells each however many characters they
/// are: the fit that passes a line through verbatim measures cells,
/// or a CJK line walks past the terminal edge with no wrapped row
/// beneath it.
#[test]
fn wrap_passes_a_line_through_only_when_it_fits_in_cells() {
    let wide: String = "中".repeat(45);
    let line = Line::from(Span::raw(wide.clone()));
    let rows = wrap_line(&line, 60);
    assert_eq!(rows.len(), 2, "90 cells at width 60 wrap to 2 rows");
    let joined: String = rows
        .iter()
        .flat_map(|row| row.iter().map(|span| span.content.clone()))
        .collect();
    assert_eq!(joined, wide);
    let width: usize = rows[0].iter().map(|span| span.content.width()).sum();
    assert!(width <= 60, "no row exceeds the width: {width}");
    // A line that fits in cells still passes through in one piece.
    let fits = Line::from(Span::raw("中".repeat(30)));
    assert_eq!(wrap_line(&fits, 60).len(), 1);
}

/// A word wider than the row is hard-split: no row exceeds the width
/// and the pieces stay in order.
#[test]
fn wrap_hard_splits_oversized_words() {
    let word = "x".repeat(100);
    let line = Line::from(Span::raw(word.clone()));
    let rows = wrap_line(&line, 30);
    assert!(rows.len() >= 4, "100 chars at width 30 need 4 rows");
    let joined: String = rows
        .iter()
        .flat_map(|row| row.iter().map(|span| span.content.clone()))
        .collect();
    assert_eq!(joined, word);
    for row in &rows {
        let row_width: usize = row.iter().map(|span| span.content.width()).sum();
        assert!(row_width <= 30, "row exceeds width: {row:?}");
    }
}

/// A link label wrapped across rows keeps its cells, one run per row,
/// so a click on any piece opens the same URL.
#[test]
fn a_wrapped_link_keeps_its_cells_on_each_row() {
    use crate::markdown::LinkSpan;
    let label = "alpha beta gamma";
    let line = Line::from(vec![
        Span::raw("lead "),
        Span::styled(
            label,
            ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::UNDERLINED),
        ),
    ]);
    let link = LinkSpan {
        row: 0,
        start: 5,
        end: 5 + label.width(),
        url: "https://example.com".to_owned(),
    };
    let (rows, links) = wrap_line_with_links(&line, 12, std::slice::from_ref(&link));
    assert!(rows.len() > 1, "the label wraps: {rows:?}");
    assert_eq!(
        links.iter().map(|link| link.row).collect::<BTreeSet<_>>(),
        (0..rows.len()).collect::<BTreeSet<_>>(),
        "every row the label crosses reports its cells: {links:?}"
    );
    let mut covered = String::new();
    for cell in &links {
        assert_eq!(cell.url, "https://example.com");
        let text: String = rows[cell.row]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        let piece: String = text
            .chars()
            .skip(cell.start)
            .take(cell.end - cell.start)
            .collect();
        covered.push_str(&piece);
        covered.push(' ');
    }
    assert_eq!(
        covered.split_whitespace().collect::<Vec<_>>(),
        ["alpha", "beta", "gamma"]
    );
}

/// The footer reads the bare model name: an OpenRouter id's vendor
/// prefix is cut, plain ids pass through.
#[test]
fn the_footer_model_cuts_the_vendor_prefix() {
    assert_eq!(
        footer_model("apodex/apodex-1.1-mini:free"),
        "apodex-1.1-mini:free"
    );
    assert_eq!(footer_model("gemini-3.8-flash"), "gemini-3.8-flash");
}

/// A sentence wraps at word boundaries, in order, each row within the
/// width.
#[test]
fn wrap_breaks_at_word_boundaries_in_order() {
    let text = "alpha beta gamma delta epsilon zeta eta theta iota kappa".to_owned();
    let line = Line::from(Span::raw(text.clone()));
    let rows = wrap_line(&line, 20);
    let joined = rows
        .iter()
        .flat_map(|row| row.iter().map(|span| span.content.to_string()))
        .collect::<Vec<_>>()
        .join(" ");
    let expected = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        joined.split_whitespace().collect::<Vec<_>>().join(" "),
        expected
    );
    for row in &rows {
        let row_width: usize = row.iter().map(|span| span.content.width()).sum();
        assert!(row_width <= 20, "row exceeds width: {row:?}");
    }
    assert!(
        rows[0].iter().any(|span| span.content.contains("alpha")),
        "the first word stays on the first row"
    );
    assert!(
        rows.last()
            .unwrap()
            .iter()
            .any(|span| span.content.contains("kappa")),
        "the last word lands on the last row"
    );
}

/// Before the flow's first update lands, the dialog names the wait:
/// a spinner over "loading…", not an empty box.
#[test]
fn the_flow_stage_shows_a_spinner_before_its_first_update() {
    let mut dialog = crate::screens::AddInstanceDialog::new(&rhema_config::Profile::default());
    dialog.stage = crate::screens::DialogStage::Flow;
    dialog.flow_started = Some(std::time::Instant::now());
    let backend = TestBackend::new(60, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::ui::dialogs::render_add_dialog(
                frame,
                &dialog,
                &crate::palette::DARK,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..buffer.area.height)
        .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
        .collect();
    // Frame zero of the braille spinner, the note beside it.
    assert!(screen.contains('⠋'), "{screen}");
    assert!(screen.contains("loading…"), "{screen}");
}

/// Once the flow reports, the loading line steps aside: the
/// instruction and the progress note are the only body.
#[test]
fn the_loading_line_leaves_once_the_flow_reports() {
    let mut dialog = crate::screens::AddInstanceDialog::new(&rhema_config::Profile::default());
    dialog.stage = crate::screens::DialogStage::Flow;
    dialog.flow_started = Some(std::time::Instant::now());
    dialog.flow_waiting = Some("waiting for you to finish in the browser".into());
    let backend = TestBackend::new(60, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::ui::dialogs::render_add_dialog(
                frame,
                &dialog,
                &crate::palette::DARK,
                &mut Vec::new(),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..buffer.area.height)
        .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
        .collect();
    assert!(!screen.contains("loading…"), "{screen}");
    assert!(screen.contains("waiting for you to finish"), "{screen}");
}

/// The flow stage's link is a pair of buttons, not a wrapped URL:
/// the full query string never reaches the screen, the host does,
/// and each button has its own click target.
#[test]
fn the_flow_stage_renders_open_and_copy_buttons() {
    let mut dialog = crate::screens::AddInstanceDialog::new(&rhema_config::Profile::default());
    dialog.stage = crate::screens::DialogStage::Flow;
    dialog.flow_instruction = Some(rhema_provider::LoginInstruction {
        text: "sign in with ChatGPT".into(),
        url: Some(
            "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_long".into(),
        ),
        code: None,
    });
    dialog.flow_waiting = Some("waiting for the browser".into());
    dialog.flow_notice = Some("link copied to the clipboard".into());
    let backend = TestBackend::new(60, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut hits = Vec::new();
    terminal
        .draw(|frame| {
            crate::ui::dialogs::render_add_dialog(frame, &dialog, &crate::palette::DARK, &mut hits)
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..buffer.area.height)
        .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
        .collect();
    assert!(screen.contains("[ enter open in browser ]"), "{screen}");
    assert!(screen.contains("[ c copy link ]"), "{screen}");
    assert!(screen.contains("link: auth.openai.com"), "{screen}");
    assert!(screen.contains("link copied to the clipboard"), "{screen}");
    assert!(
        !screen.contains("client_id"),
        "the full URL stays off the screen: {screen}"
    );
    let open = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, crate::app::SettingsHit::DialogFlowOpen))
        .count();
    let copy = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, crate::app::SettingsHit::DialogFlowCopy))
        .count();
    assert_eq!((open, copy), (1, 1), "one target per button: {hits:?}");
}

#[cfg(all(test, feature = "mock"))]
mod scroll_tests {
    use crate::app::{App, AppSetup, RunOptions};
    use crate::events::OwnedEvent;
    use crate::palette::DARK;
    use crate::palette::ThemeKind;
    use crate::ui::footer::footer_folder;
    use crate::ui::input::{
        cursor_at_rows, format_bytes, image_chip_label, input_layout, input_rows,
    };
    use crate::ui::status::elapsed_text;
    use crate::ui::{render, wrap_line};
    use ratatui::text::Line;
    use std::collections::BTreeMap;
    use unicode_width::UnicodeWidthStr;

    use crate::screens::{CatalogModel, ChatState, Chip};
    use crate::store::MemoryStore;
    use ratatui::{Terminal, backend::TestBackend};
    use rhema_core::Usage;
    use rhema_provider::ModelCard;
    use std::num::NonZeroU32;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn chat_app() -> App {
        // Per test call, not per process: two `chat_app`s in one test
        // binary used to share one pid-named home. `temp_dir` stamps
        // the nanos and registers the dir for the exit-time sweep.
        app_with_home(Some(
            rhema_bash::init::temp_dir("rhema-app-home").expect("the app home provisions"),
        ))
    }

    fn app_with_home(home: Option<PathBuf>) -> App {
        let mut personal = rhema_config::Profile {
            model: Some("m".into()),
            ..rhema_config::Profile::default()
        };
        personal.upsert_instance(
            "google",
            rhema_config::ProviderInstance {
                provider: "google".into(),
                api_key: Some("k".into()),
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        let config = crate::store::Config {
            settings: rhema_config::Settings {
                profiles: BTreeMap::from([("personal".to_owned(), personal)]),
                ..rhema_config::Settings::default()
            },
            ..Default::default()
        };
        let mut app = App::new(AppSetup {
            store: Arc::new(MemoryStore::default()),
            checkpoint: None,
            sessions_base: None,
            config,
            backend: Some(crate::app::Backend::Google {
                api_key: "k".into(),
            }),
            session: rhema_core::Session::default(),
            secrets: None,
            sandboxed: None,
            sandbox_machines: crate::sandbox::SandboxMachines::default(),
            home,
            onboard: false,
            options: RunOptions {
                colors: crate::palette::Palette::Rhema,
                theme: ThemeKind::Dark,
                background: crate::palette::Background::Rhema,
                m3_source: None,
                custom: None,
                icons: crate::icons::Flavor::Unicode,
                cursor: crate::cursor::CursorStyle::Default,
                scrollbar: true,
                thinking: rhema_core::request::ThinkingEffort::Default,
                profile: Some("personal".into()),
                workspace: PathBuf::from("."),
                max_steps: NonZeroU32::new(4).unwrap(),
                no_transcript: false,
                base_system: None,
                save: None,
            },
        })
        .unwrap();
        // `App::new` probes the host for missing tools, and the strip
        // naming them rides the transcript canvas under the banner. On
        // a machine without the probed tools the strip wraps into rows
        // that fill this harness's 12-row viewport, and every screen
        // assertion here answers for the strip, not the transcript.
        // The harness pins an empty probe: hermetic across hosts; the
        // strip's own test sets `missing_tools` back by hand.
        app.missing_tools.clear();
        app
    }

    fn screen_text(app: &mut App) -> String {
        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect()
    }

    /// The startup tools strip rides the transcript header: one row
    /// under the banner naming the probed tools this machine misses, and
    /// the ask that installs them. It shows once with the banner and
    /// scrolls away as the conversation grows; the prompt's environment
    /// section carries the same facts from the first turn on.
    #[test]
    fn the_missing_tools_strip_sits_under_the_banner() {
        let mut app = chat_app();
        app.missing_tools = vec!["fd".into(), "jq".into()];
        // A wide frame: the strip's whole sentence must fit, where the
        // shared 40-column harness would clip it mid-clause.
        let rows = {
            let backend = TestBackend::new(90, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(&mut app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol().to_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let banner_row = rows
            .iter()
            .position(|row| row.contains(crate::VERSION_LABEL))
            .expect("the banner draws");
        assert!(
            rows[banner_row + 2].contains("missing tools: fd, jq"),
            "the strip sits under the banner's blank row: {rows:?}"
        );
        assert!(
            rows[banner_row + 2].contains("ask the agent to install them"),
            "the strip names the ask: {rows:?}"
        );
    }

    /// The startup check's answer rides the banner: one line under the
    /// version label naming the three ways to install, gone once the
    /// install landed.
    #[test]
    fn the_banner_announces_an_available_update() {
        let mut app = chat_app();
        app.update.check = crate::screens::UpdateCheck::Done(Ok("99.0.0".to_owned()));
        let rows_at = |app: &mut App, width: u16| {
            let backend = TestBackend::new(width, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol().to_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let rows = rows_at(&mut app, 110);
        let banner = rows
            .iter()
            .position(|row| row.contains(crate::VERSION_LABEL))
            .expect("the banner draws");
        assert!(
            rows[banner + 1].contains("A new update is available."),
            "the notice sits right under the version: {rows:?}"
        );
        assert!(
            rows[banner + 1].contains("/update") && rows[banner + 1].contains("rhema update"),
            "the notice carries both commands: {rows:?}"
        );
        assert!(
            rows[banner + 1].contains("Settings -> Update"),
            "the notice names the page: {rows:?}"
        );
        assert!(
            rows[banner + 2].trim().is_empty(),
            "the banner's blank row follows the notice: {rows:?}"
        );

        // The install landed: the new version is on disk and waiting for
        // a restart, so the banner stops asking.
        app.update.install =
            crate::screens::UpdateInstall::Done(Ok("installed rhema 99.0.0".to_owned()));
        let rows = rows_at(&mut app, 110);
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("A new update is available.")),
            "a landed install retires the ask: {rows:?}"
        );
    }

    /// A background shell pins one line under the spinner: its badge, the
    /// command as the model wrote it, and how long this process has
    /// watched it.
    #[test]
    fn a_running_job_pins_a_line_with_its_command_and_age() {
        let mut app = chat_app();
        app.jobs = Some(crate::jobs::JobsHandle::stub(vec![crate::jobs::JobEntry {
            row: rhema_bash::jobs::JobRow {
                id: "abc".to_owned(),
                run_key: None,
                status: "running".to_owned(),
                exit_code: None,
                command: "npm run dev".to_owned(),
                session: Some("s1".to_owned()),
                started_at: None,
            },
            age: std::time::Duration::from_secs(65),
        }]));
        let text = screen_text(&mut app);
        assert!(text.contains("npm run dev"), "{text}");
        assert!(text.contains("1min 5s"), "{text}");
    }

    /// A selection reverses exactly the cells its text covers: the
    /// painter reads the same row strings the copy does, so the two
    /// cannot disagree.
    #[test]
    fn a_selection_reverses_the_cells_it_covers() {
        use crate::app::selection::Selection;
        use ratatui::style::Modifier;

        let mut app = chat_app();
        app.transcript.push_notice("hello world");
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        let area = app.transcript_view.area;
        let row = app
            .transcript_view
            .rows
            .iter()
            .position(|row| row.contains("hello"))
            .expect("the notice is drawn");
        let start_col = app.transcript_view.rows[row].find("hello").unwrap() as u16;
        let mut selection = Selection::new(
            (area.x + start_col, area.y + row as u16),
            app.transcript_view.top,
        );
        selection.extend((area.x + start_col + 5, area.y + row as u16));
        app.selection = Some(selection);
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        let y = area.y + row as u16;
        let reversed = |x: u16| {
            terminal.backend().buffer()[(x, y)]
                .modifier
                .contains(Modifier::REVERSED)
        };
        for x in area.x + start_col..area.x + start_col + 5 {
            assert!(reversed(x), "cell {x} carries the highlight");
        }
        assert!(
            !reversed(area.x + start_col + 5),
            "the cell after the selection stays plain"
        );
    }

    /// While the model streams, rows land below the selection. The
    /// viewport stays on the row the drag started from, so the highlight
    /// keeps covering the same words and the copy reads them back.
    #[test]
    fn streaming_output_does_not_move_a_selection() {
        use crate::app::selection::{self, Selection};

        let mut app = chat_app();
        app.transcript
            .push_user(&format!("{} hello", "word ".repeat(200)), Vec::new());
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        let area = app.transcript_view.area;
        let row = app
            .transcript_view
            .rows
            .iter()
            .rposition(|row| row.contains("hello"))
            .expect("the line is drawn");
        let byte = app.transcript_view.rows[row].rfind("hello").unwrap();
        let col =
            unicode_width::UnicodeWidthStr::width(&app.transcript_view.rows[row][..byte]) as u16;
        let mut selection =
            Selection::new((area.x + col, area.y + row as u16), app.transcript_view.top);
        selection.extend((area.x + col + 5, area.y + row as u16));
        app.selection = Some(selection);
        let pinned = selection.viewport_top;

        // The model keeps writing after the selection lands.
        app.transcript.push_notice("still writing");
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        assert_eq!(app.transcript_view.top, pinned, "the window stayed put");
        assert_eq!(
            selection::text(&app.transcript_view, selection),
            "hello",
            "the drag still covers the word it started on"
        );
        assert!(
            app.transcript_view.rail.is_some(),
            "the pinned window reads as history"
        );

        // Clearing the selection leaves the view where the user saw it;
        // the new output waits below until they scroll to the tail.
        app.selection = None;
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert_eq!(app.transcript_view.top, pinned, "the window stays put");
        assert!(
            !app.transcript_view
                .rows
                .iter()
                .any(|row| row.contains("still writing")),
            "the new output is below the frozen window"
        );
        app.chat.scroll = 0;
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert!(
            app.transcript_view
                .rows
                .iter()
                .any(|row| row.contains("still writing")),
            "the new output waits at the tail"
        );
    }

    /// A drag across a prompt bubble copies its words and not the box:
    /// the cap, the foot, and the border cells are chrome, and the
    /// highlight leaves them plain.
    #[test]
    fn a_selection_over_a_prompt_bubble_skips_its_frame() {
        use crate::app::selection::{self, Selection};
        use ratatui::style::Modifier;

        let mut app = chat_app();
        app.transcript.push_user("hello there", Vec::new());
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        assert!(
            !app.transcript_view.bubbles.is_empty(),
            "the drawn frame records its geometry"
        );
        let area = app.transcript_view.area;
        let cap = app
            .transcript_view
            .rows
            .iter()
            .position(|row| row.contains('╭'))
            .expect("the bubble cap is drawn");
        let foot = app
            .transcript_view
            .rows
            .iter()
            .position(|row| row.contains('╰'))
            .expect("the bubble foot is drawn");
        let body = cap + 1;
        assert!(app.transcript_view.rows[body].contains("hello there"));

        let mut selection = Selection::new((area.x, area.y + cap as u16), app.transcript_view.top);
        selection.extend((area.right() - 1, area.y + foot as u16));
        assert_eq!(
            selection::text(&app.transcript_view, selection),
            "hello there",
            "the copy is the message, not the box"
        );

        app.selection = Some(selection);
        terminal.draw(|frame| render(&mut app, frame)).unwrap();

        let buffer = terminal.backend().buffer();
        let reversed = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::REVERSED);
        // No cell of the cap or the foot carries the highlight.
        for x in area.x..area.right() {
            assert!(
                !reversed(x, area.y + cap as u16),
                "cap cell {x} stays plain"
            );
            assert!(
                !reversed(x, area.y + foot as u16),
                "foot cell {x} stays plain"
            );
        }
        // The border cells of the body stay plain; the words between
        // them carry the highlight.
        let body_y = area.y + body as u16;
        let row = &app.transcript_view.rows[body];
        let border = row.chars().position(|ch| ch == '│').unwrap() as u16;
        assert!(
            !reversed(area.x + border, body_y),
            "the left border stays plain"
        );
        let byte = row.find("hello").unwrap();
        let word = unicode_width::UnicodeWidthStr::width(&row[..byte]) as u16;
        assert!(
            reversed(area.x + word, body_y),
            "the message is highlighted"
        );
    }

    #[test]
    fn elapsed_time_reads_as_a_clock() {
        assert_eq!(elapsed_text(std::time::Duration::from_secs(42)), "42s");
        assert_eq!(
            elapsed_text(std::time::Duration::from_secs(2055)),
            "34min 15s"
        );
        assert_eq!(
            elapsed_text(std::time::Duration::from_secs(3900)),
            "1h 5min"
        );
    }

    /// A background subagent job pins its live line under the spinner,
    /// read off the wire's registry at every redraw: working, it spins
    /// with the delegate's name and job id and phase; finished, the
    /// line leaves at once, the transcript's finish notice carries the
    /// outcome now, and the strip pins working jobs only.
    #[tokio::test]
    async fn a_working_subagent_pins_its_line_under_the_spinner() {
        use rhema_core::{EventSink, ProviderError};
        use rhema_subagents::SubagentTools;

        /// Never answers: a job parked in its model stream.
        struct Hanging;
        /// Answers one report and ends.
        struct Report;

        #[async_trait::async_trait]
        impl rhema_core::ModelProvider for Hanging {
            async fn complete(
                &self,
                _req: rhema_core::ModelRequest,
                _sink: &mut dyn EventSink,
            ) -> Result<rhema_core::ModelOutput, ProviderError> {
                std::future::pending().await
            }
        }

        #[async_trait::async_trait]
        impl rhema_core::ModelProvider for Report {
            async fn complete(
                &self,
                _req: rhema_core::ModelRequest,
                _sink: &mut dyn EventSink,
            ) -> Result<rhema_core::ModelOutput, ProviderError> {
                Ok(rhema_core::ModelOutput {
                    message: rhema_core::Message::text(rhema_core::Role::Assistant, "the report"),
                    stop_reason: rhema_core::StopReason::EndTurn,
                    usage: rhema_core::Usage::default(),
                })
            }
        }

        let mut app = chat_app();
        app.turn.running = true;
        let shell = Arc::new(rhema_host_agent::ShellTools::new(std::env::temp_dir()));
        let tools = Arc::new(SubagentTools::new(Arc::new(Hanging), shell, "m"));
        app.subagents = Some(tools.handle());
        let start = rhema_core::ToolCall {
            id: "c1".into(),
            name: "subagent".into(),
            args: serde_json::json!({"prompt": "explore"}),
            ..rhema_core::ToolCall::default()
        };
        let _ = rhema_core::ToolResolver::resolve(
            tools.as_ref(),
            start.clone(),
            &rhema_core::ToolContext::default(),
        )
        .await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app
            .subagent_jobs()
            .first()
            .is_none_or(|job| job.phase == "queued")
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the job never started"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Wide enough that the pinned line never clips: the strip does
        // not wrap, a narrow screen would cut the figures off.
        let screen = {
            let backend = TestBackend::new(100, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(&mut app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };
        assert!(screen.contains("general-purpose (job-1)"), "{screen}");
        assert!(screen.contains("thinking"), "{screen}");

        // Finished: the line leaves at once; the finish event names the
        // outcome the transcript notice will carry.
        let tools = {
            let shell = Arc::new(rhema_host_agent::ShellTools::new(std::env::temp_dir()));
            Arc::new(SubagentTools::new(Arc::new(Report), shell, "m"))
        };
        app.subagents = Some(tools.handle());
        let _ = rhema_core::ToolResolver::resolve(
            tools.as_ref(),
            start,
            &rhema_core::ToolContext::default(),
        )
        .await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let finished = loop {
            let events = app.subagents.as_ref().unwrap().take_finished();
            if !events.is_empty() {
                break events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the job never finished"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert_eq!(
            finished[0].line,
            "Subagent general-purpose (job-1) has finished."
        );
        let screen = screen_text(&mut app);
        assert!(
            !screen.contains("general-purpose (job-1)"),
            "a finished job is not pinned: {screen}"
        );

        // The fetch still serves the cached report; the strip stays
        // empty either way.
        let fetch = rhema_core::ToolCall {
            id: "c2".into(),
            name: "subagent".into(),
            args: serde_json::json!({"id": "job-1"}),
            ..rhema_core::ToolCall::default()
        };
        let _ = rhema_core::ToolResolver::resolve(
            tools.as_ref(),
            fetch,
            &rhema_core::ToolContext::default(),
        )
        .await;
        let screen = screen_text(&mut app);
        assert!(!screen.contains("general-purpose (job-1)"), "{screen}");
    }

    /// A subagent call's transcript row reads as delegation in the
    /// work-log shape: one tab of inset, the subagent badge, action,
    /// job id, and model, with the prompt left off.
    #[test]
    fn a_subagent_call_renders_as_delegation() {
        let mut app = chat_app();
        app.transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "subagent".into(),
        });
        app.transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: r#"{"prompt": "explore the repo", "model": "opencode-go/deepseek-v4.1-flash"}"#
                .into(),
        });
        app.transcript.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "started a subagent as job-1 in the background. When its report is announced"
                .into(),
            is_error: false,
            code: None,
        });
        let crate::transcript::Line::ToolCall {
            name,
            args,
            ok,
            code,
            job_id,
            ..
        } = &app.transcript.lines()[0]
        else {
            panic!("the subagent call is one tool line");
        };
        assert_eq!(
            job_id.as_deref(),
            Some("job-1"),
            "the start result names the job"
        );
        let rows = super::pane::tool_call_rows(
            name,
            args,
            *ok,
            *code,
            job_id.as_deref(),
            80,
            &DARK,
            &crate::icons::UNICODE,
        );
        let drawn: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            drawn,
            "        @ Started a subagent · job-1 · opencode-go/deepseek-v4.1-flash"
        );
        assert!(
            !drawn.contains("explore"),
            "the prompt stays off the row: {drawn}"
        );
        assert!(!drawn.contains('✓'), "success is unmarked: {drawn}");
    }

    /// A zoom call's row shows the range it opened in the same work-log
    /// shape, with its own icon and no raw argument dump.
    #[test]
    fn a_zoom_call_renders_its_arguments() {
        let mut app = chat_app();
        app.transcript.apply(&OwnedEvent::ToolCallStart {
            id: "c1".into(),
            name: "zoom".into(),
        });
        app.transcript.apply(&OwnedEvent::ToolCallArgsDelta {
            id: "c1".into(),
            delta: r#"{"id": 3, "n": 2}"#.into(),
        });
        app.transcript.apply(&OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "3+2|the third message".into(),
            is_error: false,
            code: None,
        });
        let crate::transcript::Line::ToolCall {
            name,
            args,
            ok,
            code,
            job_id,
            ..
        } = &app.transcript.lines()[0]
        else {
            panic!("the zoom call is one tool line");
        };
        let rows = super::pane::tool_call_rows(
            name,
            args,
            *ok,
            *code,
            job_id.as_deref(),
            80,
            &DARK,
            &crate::icons::UNICODE,
        );
        let drawn: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(drawn, "        ⊕ Zoomed · messages 3–4 (2)");
        assert!(
            !drawn.contains("zoom("),
            "the raw call stays off the row: {drawn}"
        );
        assert!(!drawn.contains('✓'), "success is unmarked: {drawn}");
    }

    /// The native rows cover every subagent shape and the zoom paging
    /// detail, and a failure lands as the same trailing mark as bash.
    #[test]
    fn native_tool_rows_cover_their_shapes() {
        let render = |name: &str, args: &str, ok, code, job_id| {
            let rows = super::pane::tool_call_rows(
                name,
                args,
                ok,
                code,
                job_id,
                80,
                &DARK,
                &crate::icons::UNICODE,
            );
            rows.into_iter()
                .map(|line| {
                    line.spans
                        .into_iter()
                        .map(|span| span.content.into_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            render("subagent", r#"{"id": "job-1"}"#, Some(true), None, None)[0],
            "        @ Fetched a subagent report · job-1"
        );
        assert_eq!(
            render(
                "subagent",
                r#"{"id": "job-1", "prompt": "keep going"}"#,
                Some(true),
                None,
                None
            )[0],
            "        @ Sent a follow-up to a subagent · job-1"
        );
        assert_eq!(
            render(
                "subagent",
                r#"{"prompt": "explore", "model": "m"}"#,
                Some(true),
                None,
                Some("job-2")
            )[0],
            "        @ Started a subagent · job-2 · m"
        );
        assert_eq!(
            render("zoom", r#"{"id": 3}"#, Some(true), None, None)[0],
            "        ⊕ Zoomed · message 3"
        );
        assert_eq!(
            render(
                "zoom",
                r#"{"id": 3, "n": 2, "at": 4096}"#,
                Some(true),
                None,
                None
            )[0],
            "        ⊕ Zoomed · messages 3–4 (2) · at 4096"
        );
        let failed = render("zoom", r#"{"id": 3}"#, Some(false), None, None)[0].clone();
        assert!(failed.ends_with('✗'), "the failure mark trails: {failed}");
    }

    /// A tool with no dedicated renderer falls back to the work-log row
    /// shape: indented like the native rows, and a failed call names the
    /// tool it tried instead of showing the bare name beside a mark.
    #[test]
    fn a_generic_tool_row_indents_and_names_a_failed_call() {
        let render = |name: &str, args: &str, ok| {
            let rows = super::pane::tool_call_rows(
                name,
                args,
                ok,
                None,
                None,
                80,
                &DARK,
                &crate::icons::UNICODE,
            );
            rows.into_iter()
                .map(|line| {
                    line.spans
                        .into_iter()
                        .map(|span| span.content.into_owned())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        // A running call shows the described name, indented like the rest.
        assert_eq!(render("mystery", "{}", None)[0], "        ⌁ mystery");
        // A succeeded call shows the description with no failure mark.
        assert_eq!(render("mystery", "{}", Some(true))[0], "        ⌁ mystery");
        // A failed call says what was tried, in the error color, with the
        // trailing failure mark.
        let failed = render("search", "{}", Some(false))[0].clone();
        assert!(
            failed.contains("Tried unknown tool 'search'"),
            "the failed call names the tool: {failed}"
        );
        assert!(
            failed.starts_with("        "),
            "the row is indented: {failed}"
        );
        assert!(failed.ends_with('✗'), "the failure mark trails: {failed}");
    }

    /// The providers page lists one row per instance with its provider,
    /// without an active mark, and closes the list with the add row.
    #[test]
    fn the_providers_page_lists_instances_without_an_active_mark() {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.stored.instances.insert(
            "home".to_owned(),
            rhema_config::ProviderInstance {
                provider: "llama-cpp".into(),
                api_key: None,
                secret_ref: None,
                base_url: Some("http://home:8080".into()),
                api: None,
                upstream: None,
            },
        );
        settings.stored.instances.insert(
            "work sub".to_owned(),
            rhema_config::ProviderInstance {
                provider: "copilot".into(),
                api_key: Some("g".into()),
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        settings.stored.provider = Some("copilot".into());
        settings.stored.instance = Some("work sub".into());

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut hits = Vec::new();
        terminal
            .draw(|frame| {
                let _ = crate::ui::settings::render_settings(
                    frame,
                    &settings,
                    &crate::palette::DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(screen.contains("home (llama-cpp)"), "{screen}");
        assert!(screen.contains("work sub (copilot)"), "{screen}");
        assert_eq!(screen.matches(" active").count(), 0, "{screen}");
        assert!(screen.contains("+ Add a new instance..."), "{screen}");
        // One click target per rendered row: the three instance rows.
        let page_rows = hits
            .iter()
            .filter(|(_, hit)| matches!(hit, crate::app::SettingsHit::PageRow(_)))
            .count();
        assert_eq!(page_rows, 3, "two instances plus the add row: {hits:?}");
    }

    /// The flow's instruction wraps: a device-grant URL and its code
    /// exceed the box's width, and a cut-off code cannot be typed.
    #[test]
    fn the_flow_instruction_wraps_instead_of_cutting_off() {
        let mut dialog = crate::screens::AddInstanceDialog::new(&rhema_config::Profile::default());
        dialog.stage = crate::screens::DialogStage::Flow;
        dialog.flow_instruction = Some(rhema_provider::LoginInstruction {
            text: "open https://github.com/login/device in a browser and enter the code there"
                .into(),
            url: None,
            code: Some("ABCD-1234".into()),
        });
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                crate::ui::dialogs::render_add_dialog(
                    frame,
                    &dialog,
                    &crate::palette::DARK,
                    &mut Vec::new(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        // The text's tail made it onto a wrapped second line, and the
        // code renders whole below it.
        assert!(screen.contains("enter the"), "{screen}");
        assert!(screen.contains("code there"), "{screen}");
        assert!(screen.contains("ABCD-1234"), "{screen}");
    }

    #[test]
    fn palette_descriptions_align_in_one_column() {
        let mut app = chat_app();
        app.chat.input = "/".to_owned();
        app.chat.cursor = 1;

        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };

        // Each command's description starts at the same column: the
        // longest name plus the three-space gap.
        let mut columns = Vec::new();
        for y in 0..buffer.area.height {
            let row = row_text(y);
            if let Some(pos) = row.find("pick the model") {
                columns.push(("pick the model", pos));
            }
            if let Some(pos) = row.find("reasoning effort") {
                columns.push(("reasoning effort", pos));
            }
        }
        assert_eq!(columns.len(), 2, "all searched rows visible: {columns:?}");
        assert!(
            columns.iter().all(|(_, pos)| *pos == columns[0].1),
            "descriptions misaligned: {columns:?}"
        );
    }

    /// The footer's home is the environment's resolution, not `HOME`
    /// alone: windows keeps `HOME` unset and names the home in
    /// `USERPROFILE`, so the trim must read that second name too.
    #[test]
    fn the_footer_home_reads_the_environment_resolution() {
        let app = app_with_home(None);
        assert_eq!(app.home, rhema_config::user_home().ok());
    }

    /// The footer's folder: the home and its `Documents` trim away, and
    /// at most two parents ride beside the folder itself, three
    /// folders in all.
    #[test]
    fn the_footer_folder_trims_home_and_caps_parents() {
        let home = Path::new("/home/u");
        // The home-trimmed workspace reads as its projects path.
        assert_eq!(
            footer_folder(Path::new("/home/u/Documents/prjs/rhema"), Some(home)),
            (String::new(), vec!["prjs".to_owned()], "rhema".to_owned())
        );
        // Deeper than three folders: what fell off leaves the ellipsis.
        assert_eq!(
            footer_folder(Path::new("/home/u/prjs/a/b/c/d/e"), Some(home)),
            (
                "…/".to_owned(),
                vec!["c".to_owned(), "d".to_owned()],
                "e".to_owned()
            )
        );
        // Outside the home, a whole absolute path keeps its root slash.
        assert_eq!(
            footer_folder(Path::new("/var/log/app"), None),
            (
                "/".to_owned(),
                vec!["var".to_owned(), "log".to_owned()],
                "app".to_owned()
            )
        );
        // Nothing left after the trim: the name itself.
        assert_eq!(
            footer_folder(Path::new("/home/u"), Some(home)),
            (String::new(), Vec::new(), "u".to_owned())
        );
        assert_eq!(
            footer_folder(Path::new("/home/u/Documents"), Some(home)),
            (String::new(), Vec::new(), "Documents".to_owned())
        );
        // Filesystem root: a bare slash, no parents.
        assert_eq!(
            footer_folder(Path::new("/"), Some(home)),
            (String::new(), Vec::new(), "/".to_owned())
        );
    }

    /// The windows spelling trims by the same rule: the separators
    /// fold, the drive component never shows, and the verbatim prefix
    /// a windows canonicalize adds has been stripped upstream, the
    /// footer spells '/' whatever the host.
    #[test]
    fn the_footer_trims_a_windows_path_the_same_way() {
        let home = Path::new(r"C:\Users\u");
        assert_eq!(
            footer_folder(Path::new(r"C:\Users\u\Documents\prjs\rhema"), Some(home)),
            (String::new(), vec!["prjs".to_owned()], "rhema".to_owned())
        );
        // Outside the home: absolute, so the slash prefix rides, and
        // the drive letter stays out of the parents.
        assert_eq!(
            footer_folder(Path::new(r"D:\work\foo"), Some(home)),
            ("/".to_owned(), vec!["work".to_owned()], "foo".to_owned())
        );
    }

    /// The window title: the mark, then the workspace as the footer
    /// spells it, the home trim, the capped parents. No badge glyph:
    /// title bars render plain text, and the badge arrives as tofu.
    #[test]
    fn the_window_title_reads_like_the_footer() {
        use crate::ui::footer::window_title;
        let mut app = chat_app();
        app.home = Some(PathBuf::from("/home/u"));
        app.options.workspace = PathBuf::from("/home/u/Documents/prjs/rhema");
        assert_eq!(window_title(&app), "ῥ · prjs/rhema");
        // Deeper than the footer's three folders: the ellipsis rides.
        app.options.workspace = PathBuf::from("/home/u/prjs/a/b/c/d/e");
        assert_eq!(window_title(&app), "ῥ · …/c/d/e");
    }

    /// The footer carries the folder badge: the trimmed workspace path
    /// with its folder at the end, the model a separator behind it.
    #[test]
    fn the_footer_shows_the_workspace_folder() {
        let mut app = chat_app();
        // The harness profile names no provider, so the footer would
        // take the login hint; a provider renders the model instead.
        app.config.profiles.get_mut("personal").unwrap().provider = Some("google".to_owned());
        app.home = Some(PathBuf::from("/home/u"));
        app.options.workspace = PathBuf::from("/home/u/Documents/prjs/rhema");
        let screen = screen_text(&mut app);
        assert!(screen.contains("prjs/rhema · m"), "{screen}");
        // Segments sit one separator apart, never two.
        assert!(!screen.contains("·  ·"), "{screen}");
    }

    /// The footer names where bash runs only when that is not the
    /// host: a local session spends no segment on it, and a running
    /// sandbox shows its kind, or its instance's name when the
    /// profile's active pointer names it.
    #[test]
    fn the_footer_names_where_bash_runs() {
        let mut app = chat_app();
        app.config.profiles.get_mut("personal").unwrap().provider = Some("google".to_owned());
        assert!(
            !screen_text(&mut app).contains("▣"),
            "the local fast path is no badge: {}",
            screen_text(&mut app)
        );
        app.sandboxed = Some(crate::sandbox::Sandboxed {
            choice: crate::args::SandboxChoice::Docker,
            target: "rhema-dev".to_owned(),
            label: "dev".to_owned(),
            tools: std::sync::Arc::new(rhema_host_agent::ShellTools::new("/workspace")),
            workspace: "/workspace".to_owned(),
            skills: Vec::new(),
            instance_lock: None,
            managed: None,
            shared: None,
            mcp: crate::mcp_config::McpStore::local(None, &Default::default()),
            session: Default::default(),
            sandbox: None,
            remote: None,
            remote_session: Default::default(),
        });
        app.config.set_for_profile(Some("personal"), |profile| {
            profile.sandbox = Some(rhema_config::SandboxSettings {
                kind: Some("docker".to_owned()),
                active: Some("dev".to_owned()),
                ..rhema_config::SandboxSettings::default()
            });
            profile.place_sandbox_instance(
                "dev",
                rhema_config::SandboxInstance {
                    kind: "docker".to_owned(),
                    target: Some("rhema-dev".to_owned()),
                    vm: None,
                    bwrap: None,
                },
            );
        });
        assert!(
            screen_text(&mut app).contains("▣ dev"),
            "the instance's name is where bash runs: {}",
            screen_text(&mut app)
        );
    }

    /// The allowance badge shows only the active backend's report: a
    /// fetch from a backend the session has since left never shows. A
    /// money amount rides bare, the icon says the unit, while a
    /// metered quota keeps its word.
    #[test]
    fn the_footer_shows_only_the_active_backend_allowance() {
        let mut app = chat_app();
        app.subscription = Some((
            "openrouter",
            Some(rhema_provider::Allowance {
                amount: "$4.12".to_owned(),
                kind: String::new(),
            }),
        ));
        // The report names openrouter; the session rides google.
        assert!(!screen_text(&mut app).contains("$4.12"));

        // Wide enough for every segment at once: the no-provider
        // footer alone already filled eighty columns, and the sandbox
        // badge made the tail clip there. What this test pins is which
        // badge shows, not a width budget.
        let draw = |app: &mut App| {
            let backend = TestBackend::new(100, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };
        app.backend = Some(crate::app::Backend::OpenRouter {
            api_key: "k".into(),
            upstream: None,
        });
        let screen = draw(&mut app);
        assert!(screen.contains("¤ $4.12"), "badge shows: {screen}");
        assert!(
            !screen.contains("$4.12 credit"),
            "no word on money: {screen}"
        );

        // A metered quota names its unit; the word is the read.
        app.subscription = Some((
            "openrouter",
            Some(rhema_provider::Allowance {
                amount: "238/300".to_owned(),
                kind: "premium".to_owned(),
            }),
        ));
        assert!(draw(&mut app).contains("¤ 238/300 premium"), "kind shows");
    }

    #[test]
    fn the_footer_shows_the_thinking_and_context_icons() {
        let mut app = chat_app();
        // Wide enough for every segment at once, the badge and the
        // gauge are the subject, not a width budget (see the allowance
        // test's note).
        let draw = |app: &mut App| {
            let backend = TestBackend::new(100, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };
        assert!(!draw(&mut app).contains("⁂ H"), "absent at default");
        assert!(
            draw(&mut app).contains("◔ 0"),
            "the empty gauge still shows"
        );

        // A named level rides with the thinking glyph, and the gauge
        // fills with the window's usage.
        app.options.thinking = rhema_core::request::ThinkingEffort::High;
        app.models.push(CatalogModel {
            provider: "google",
            instance: None,
            model: ModelCard {
                id: "m".into(),
                display_name: "m".into(),
                description: String::new(),
                input_token_limit: Some(1_048_576),
                output_token_limit: None,
                supports_vision: None,
                supports_chat: true,
                pricing: None,
                family: None,
                release_date: None,
                reasoning_levels: Vec::new(),
            },
        });
        app.usage = Some(Usage {
            cost_usd: None,
            input_tokens: 131_072,
            output_tokens: 0,
            cached_input_tokens: 0,
        });
        let screen = draw(&mut app);
        assert!(screen.contains("⁂ H"), "{screen}");
        // 131_072 of 1_048_576 is ~12%: the emptiest quarter.
        assert!(screen.contains("◔ 131k/1.0M (12.5%)"), "{screen}");
    }

    #[test]
    fn the_footer_names_the_active_profile_in_its_color() {
        let mut app = chat_app();
        app.chat.input = "/".to_owned();
        app.chat.cursor = 1;
        // chat_app runs the personal profile: the seeded default tone.
        let (name, color) = app.active_profile().expect("seeded profile");
        assert_eq!(name, "personal");
        assert_eq!(color, crate::palette::DARK.accent_text);

        // A configured color wins; unknown names read secondary.
        app.session_profile = Some("work".into());
        app.config.profiles.insert(
            "work".to_owned(),
            rhema_config::Profile {
                color: Some("#D9A643".into()),
                ..rhema_config::Profile::default()
            },
        );
        let (name, color) = app.active_profile().expect("configured profile");
        assert_eq!(name, "work");
        assert_eq!(color, ratatui::style::Color::Rgb(0xD9, 0xA6, 0x43));
    }

    #[test]
    fn the_footer_admits_when_a_profile_has_no_provider() {
        let mut app = chat_app();
        app.session_profile = Some("work".into());
        app.config
            .profiles
            .insert("work".to_owned(), rhema_config::Profile::default());

        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(screen.contains("no provider; use /login"), "{screen}");
        assert!(
            !screen.contains("Qwen"),
            "another profile's model must not leak: {screen}"
        );
    }

    #[test]
    fn long_lines_wrap_and_scroll_reaches_the_top() {
        let mut app = chat_app();
        let long = format!("{} end-marker", "word ".repeat(200));
        app.transcript.push_user(&long, Vec::new());

        // At the tail, the last word is visible.
        let text = screen_text(&mut app);
        assert!(text.contains("end-marker"), "{text}");

        // Scrolled far back, far past the top, even, the draw clamps
        // the offset to the content, and the first words are visible.
        app.chat.scroll = 1000;
        let text = screen_text(&mut app);
        assert!(text.contains("word word word"), "{text}");
        assert!(!text.contains("end-marker"), "{text}");
        // The clamp is stable: redrawing does not move it further.
        let clamped = app.chat.scroll;
        let text = screen_text(&mut app);
        assert_eq!(app.chat.scroll, clamped);
        assert!(text.contains("word word word"), "{text}");
    }

    #[test]
    fn a_long_paste_renders_as_one_inline_cell() {
        let mut app = chat_app();
        app.chat.paste("l1\nl2\nl3\nl4\nl5");
        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(
            screen.contains("❯  ▣1 5L"),
            "the chip sits on the prompt row: {screen}"
        );
        assert!(!screen.contains("l1"), "the body stays hidden: {screen}");
    }

    #[test]
    fn a_submitted_paste_renders_as_a_chip_in_the_transcript() {
        let mut app = chat_app();
        let long = "l1\nl2\nl3\nl4\nl5";
        app.transcript.push_user_with(
            &format!("look at {long} this"),
            Vec::new(),
            vec![crate::paste::PasteSpan {
                start: "look at ".len(),
                end: "look at ".len() + long.len(),
                lines: 5,
            }],
        );
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        // The chip rides inline in the prompt; the payload's body
        // and its newlines never show.
        assert!(screen.contains("look at  ▣1 5L  this"), "{screen}");
        assert!(!screen.contains("l1"), "{screen}");
    }

    #[test]
    fn a_submitted_image_renders_as_a_chip_after_the_prompt() {
        let mut app = chat_app();
        let image = rhema_core::Image::new(rhema_core::ImageMediaType::Png, "aGVsbG8=");
        app.transcript.push_user("what is this?", vec![image]);
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        // The chip names format and size; the payload itself never
        // shows.
        assert!(screen.contains("what is this? ▣1 PNG 5 B"), "{screen}");
        assert!(!screen.contains("aGVsbG8="), "{screen}");
    }

    #[test]
    fn an_image_chip_is_one_atomic_cell_like_a_paste_chip() {
        let input = format!("before{} after", ChatState::MARK);
        let image = rhema_core::Image::new(rhema_core::ImageMediaType::Png, "aGVsbG8=");
        let rows = input_layout(&input, &[Chip::Image(image)], 40, &DARK);
        // One row, text and chip in prompt order: the chip costs no row
        // of its own and accounts for its one source character.
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_chars, 13);
        let rendered: String = rows[0]
            .line
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(rendered, "❯ before ▣1 PNG 5 B  after");
        // The cursor crosses the twelve-cell chip in one step: on its
        // first cell, then past it on the following character.
        assert_eq!(cursor_at_rows(&rows, 6), Some((0, 6)));
        assert_eq!(cursor_at_rows(&rows, 7), Some((0, 18)));
    }

    #[test]
    fn image_chips_label_format_and_decoded_size() {
        assert_eq!(format_bytes(6), "6 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(12_600), "12.3 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");

        for (media_type, tag) in [
            (rhema_core::ImageMediaType::Png, "PNG"),
            (rhema_core::ImageMediaType::Jpeg, "JPEG"),
            (rhema_core::ImageMediaType::Gif, "GIF"),
            (rhema_core::ImageMediaType::Webp, "WEBP"),
        ] {
            let image = rhema_core::Image::new(media_type, "aGVsbG8=");
            assert_eq!(image_chip_label(&image, 0), format!("▣1 {tag} 5 B"));
        }
        // The size reads the decoded bytes, not the base64 length: a
        // 16800-character payload is 12600 bytes, and the padding of
        // `aGVsbG8=` is not counted as data.
        let image = rhema_core::Image::new(rhema_core::ImageMediaType::Jpeg, "a".repeat(16_800));
        assert_eq!(image_chip_label(&image, 2), "▣3 JPEG 12.3 KB");
    }

    /// A running command's output earns the preview at a second line,
    /// an instant command never flashes, or at a second of runtime,
    /// and goes when the result lands.
    #[test]
    fn a_running_command_previews_its_lines_once_earned() {
        let mut app = chat_app();
        app.turn.running = true;
        app.turn.processing = true;
        let draw = |app: &mut App| {
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };
        let chunk = |app: &mut App, id: &str, text: &str| {
            app.on_event(crate::events::UiEvent::Engine(
                crate::events::OwnedEvent::ToolOutputDelta {
                    id: id.into(),
                    chunk: text.into(),
                },
            ));
        };

        // One fresh line: the command has not earned the screen yet.
        chunk(&mut app, "c1", "compiling foo\n");
        assert!(!draw(&mut app).contains("compiling foo"));

        // A second line earns it immediately.
        chunk(&mut app, "c1", "linking bar\n");
        assert!(draw(&mut app).contains("linking bar"));

        // One line earns it once the command has run long enough.
        let mut app = chat_app();
        app.turn.running = true;
        app.turn.processing = true;
        chunk(&mut app, "c1", "compiling foo\n");
        app.turn.tool_output_at =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        assert!(draw(&mut app).contains("compiling foo"));

        // The result takes the preview back off.
        app.on_event(crate::events::UiEvent::Engine(OwnedEvent::ToolResult {
            id: "c1".into(),
            content: "ok".into(),
            is_error: false,
            code: Some(0),
        }));
        assert!(!draw(&mut app).contains("compiling foo"));
    }

    #[test]
    fn the_status_line_names_the_phase() {
        let mut app = chat_app();
        app.turn.running = true;
        let draw = |app: &mut App| {
            let backend = TestBackend::new(80, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };

        app.turn.processing = false;
        let screen = draw(&mut app);
        assert!(screen.contains("thinking"), "{screen}");

        app.turn.processing = true;
        let screen = draw(&mut app);
        assert!(screen.contains("running"), "{screen}");
        assert!(!screen.contains("thinking"), "{screen}");
    }

    #[test]
    fn the_retry_wait_counts_down_in_the_status_line() {
        let mut app = chat_app();
        app.turn.running = true;
        // Wide enough that the wait's full line fits: error, attempt,
        // countdown, and the cancel hint.
        let draw = |app: &mut App| {
            let backend = TestBackend::new(100, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };

        // The provider died mid-turn: the strip names the error, the
        // attempt the ladder is on, and the wait it announced.
        app.on_event(crate::events::UiEvent::Engine(
            crate::events::OwnedEvent::RetryWait {
                error: "network error: dead link".into(),
                delay: std::time::Duration::from_secs(30),
                attempt: 1,
                total: 6,
            },
        ));
        let screen = draw(&mut app);
        assert!(screen.contains("network error: dead link"), "{screen}");
        assert!(screen.contains("attempt 1 of 6"), "{screen}");
        assert!(screen.contains("retrying in"), "{screen}");
        assert!(screen.contains("esc cancels"), "{screen}");

        // The retry connects and streams: the wait is gone, the phase
        // is back to thinking.
        app.on_event(crate::events::UiEvent::Engine(
            crate::events::OwnedEvent::TextDelta("back".into()),
        ));
        let screen = draw(&mut app);
        assert!(screen.contains("thinking"), "{screen}");
        assert!(!screen.contains("retrying in"), "{screen}");
    }

    #[test]
    fn the_reasoning_preview_shows_and_vanishes_with_output() {
        let mut app = chat_app();
        app.turn.running = true;
        // The line ends with its newline: the preview only shows
        // completed lines.
        app.turn.thinking = "reasoning about the tree state\n".to_owned();
        let draw = |app: &mut App| {
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };

        let screen = draw(&mut app);
        assert!(screen.contains("reasoning about"), "{screen}");

        // Cleared buffer, cleared block: the strip is back to the bare
        // spinner.
        app.turn.thinking.clear();
        let screen = draw(&mut app);
        assert!(!screen.contains("reasoning about"), "{screen}");
    }

    /// The preview reveals a line only once its newline has streamed:
    /// the row still in progress stays hidden until it completes.
    #[test]
    fn the_reasoning_preview_reveals_complete_lines_only() {
        let mut app = chat_app();
        app.turn.running = true;
        let draw = |app: &mut App| {
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .flat_map(|y| {
                    (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned())
                })
                .collect::<String>()
        };

        app.turn.thinking = "first thought\nhalf a second".to_owned();
        let screen = draw(&mut app);
        assert!(screen.contains("first thought"), "{screen}");
        assert!(!screen.contains("half a second"), "{screen}");

        // The newline lands: the held-back line shows whole.
        app.turn.thinking.push('\n');
        let screen = draw(&mut app);
        assert!(screen.contains("half a second"), "{screen}");
    }

    #[test]
    fn the_spinner_sits_below_a_blank_row_and_on_the_transcript_inset() {
        let mut app = chat_app();
        app.turn.running = true;
        app.transcript.push_user("look at this", Vec::new());

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let spinner_row = (0..buffer.area.height)
            .find(|y| row_text(*y).contains("thinking"))
            .expect("spinner visible");
        assert!(
            row_text(spinner_row).starts_with(" ⠋"),
            "indented one cell: {:?}",
            row_text(spinner_row)
        );
        assert!(
            row_text(spinner_row - 1).trim_end().is_empty(),
            "a blank row above: {:?}",
            row_text(spinner_row - 1)
        );
    }

    /// Typing `/model ` must raise the model palette over the input:
    /// the rows come from the cached catalog, and tab completes into it.
    #[test]
    fn the_model_palette_renders_above_the_input() {
        use crossterm::event::{KeyCode, KeyModifiers};

        fn key(code: KeyCode) -> crossterm::event::KeyEvent {
            crossterm::event::KeyEvent::new(code, KeyModifiers::empty())
        }
        let mut app = chat_app();
        app.on_event(crate::events::UiEvent::ModelsLoaded {
            why: crate::events::FetchWhy::Bootstrap,
            remaining: 0,
            result: vec![crate::events::CatalogFetch {
                provider: "google",
                instance: None,
                result: Ok(vec![ModelCard {
                    id: "gemini-3.8-flash".into(),
                    display_name: "Gemini 3.8 Flash".into(),
                    description: String::new(),
                    input_token_limit: Some(1_048_576),
                    output_token_limit: None,
                    supports_vision: None,
                    supports_chat: true,
                    pricing: None,
                    family: None,
                    release_date: None,
                    reasoning_levels: Vec::new(),
                }]),
            }],
        });
        assert!(!app.models.is_empty(), "the catalog is cached");
        for c in "/model ".chars() {
            app.chat.handle_key(
                key(KeyCode::Char(c)),
                &app.models,
                &[],
                &[],
                &app.thinking_levels(),
                &crate::icons::UNICODE,
            );
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(
            screen.contains("google/gemini-3.8-flash"),
            "the model row is on screen: {screen}"
        );
    }

    /// Typing `/thinking ` must raise the level palette over the input:
    /// one row per level, the description dimmed beside it.
    #[test]
    fn the_thinking_palette_renders_above_the_input() {
        use crossterm::event::{KeyCode, KeyModifiers};

        fn key(code: KeyCode) -> crossterm::event::KeyEvent {
            crossterm::event::KeyEvent::new(code, KeyModifiers::empty())
        }
        let mut app = chat_app();
        for c in "/thinking ".chars() {
            app.chat.handle_key(
                key(KeyCode::Char(c)),
                &app.models,
                &[],
                &[],
                &app.thinking_levels(),
                &crate::icons::UNICODE,
            );
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(
            screen.contains("medium") && screen.contains("the default effort"),
            "the level rows are on screen: {screen}"
        );
    }

    #[test]
    fn the_palette_window_scrolls_with_the_selection() {
        use crossterm::event::{KeyCode, KeyModifiers};

        fn key(code: KeyCode) -> crossterm::event::KeyEvent {
            crossterm::event::KeyEvent::new(code, KeyModifiers::empty())
        }
        let mut app = chat_app();
        app.chat.input = "/".to_owned();
        app.chat.cursor = 1;
        // Twenty-one commands, six visible rows: twelve downs put
        // the selection on /retry, and the window must have followed
        // it.
        for _ in 0..12 {
            app.chat.handle_key(
                key(KeyCode::Down),
                &[],
                &[],
                &[],
                &[],
                &crate::icons::UNICODE,
            );
        }
        assert_eq!(app.chat.palette_index, 12);
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(
            screen.contains("/retry"),
            "the selection is shown: {screen}"
        );
        assert!(
            !screen.contains("/model"),
            "the head scrolled out: {screen}"
        );

        // And back to the top restores it.
        app.chat.palette_index = 0;
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(screen.contains("/model"), "{screen}");
    }

    #[test]
    fn the_input_box_grows_and_caps() {
        assert_eq!(input_rows("", &[], 40, &DARK), 3, "empty: one content row");
        assert_eq!(input_rows("one line", &[], 40, &DARK), 3);
        assert_eq!(input_rows("a\nb\nc", &[], 40, &DARK), 5, "one row per line");
        // Chips render inline: two of them between text cost no rows of
        // their own.
        let marked = format!("a{}{}b", ChatState::MARK, ChatState::MARK);
        let paste = Chip::Paste("x\ny\nz\nw".to_owned());
        assert_eq!(input_rows(&marked, &[paste.clone(), paste], 40, &DARK), 3);
        let wall = "x\n".repeat(20);
        assert_eq!(input_rows(&wall, &[], 40, &DARK), 10, "the cap holds");
    }

    #[test]
    fn the_cursor_maps_across_newlines_and_anchors() {
        let layout = input_layout("ab\ncd", &[], 40, &DARK);
        // End of the first line, start of the second, end of the
        // second: the newline itself is one step between them.
        assert_eq!(cursor_at_rows(&layout, 2), Some((0, 2)));
        assert_eq!(cursor_at_rows(&layout, 3), Some((1, 0)));
        assert_eq!(cursor_at_rows(&layout, 5), Some((1, 2)));

        // A chip is one step whatever its label's width: the cursor
        // lands on the border's first cell, then crosses the whole chip
        // in one step onto the next character.
        let marked = format!("a{}b", ChatState::MARK);
        let layout = input_layout(&marked, &[Chip::Paste("x\ny".to_owned())], 40, &DARK);
        assert_eq!(cursor_at_rows(&layout, 1), Some((0, 1)), "on the chip");
        assert_eq!(
            cursor_at_rows(&layout, 2),
            Some((0, 8)),
            "after the chip: chip width crossed in one step"
        );
    }

    #[test]
    fn the_cursor_counts_wide_characters_in_cells() {
        // Each wide character is one step of the source but two cells
        // of the render: the caret lands where they draw, not a step
        // short per character.
        let layout = input_layout("中文abc", &[], 40, &DARK);
        assert_eq!(cursor_at_rows(&layout, 0), Some((0, 0)));
        assert_eq!(cursor_at_rows(&layout, 1), Some((0, 2)), "after 中");
        assert_eq!(cursor_at_rows(&layout, 2), Some((0, 4)), "after 中文");
        assert_eq!(cursor_at_rows(&layout, 5), Some((0, 7)), "at the end");

        // The wide text also widens the column a chip's cursor math
        // works from.
        let marked = format!("中{}a", ChatState::MARK);
        let layout = input_layout(&marked, &[Chip::Paste("x\ny".to_owned())], 40, &DARK);
        assert_eq!(cursor_at_rows(&layout, 1), Some((0, 2)), "on the chip");
        assert_eq!(
            cursor_at_rows(&layout, 2),
            Some((0, 9)),
            "the chip crossed whole after two cells of text"
        );
    }

    #[test]
    fn chips_number_across_lines_with_their_own_payload() {
        // Anchors on different logical lines: the ids run across the
        // whole input, and each chip shows its own paste's size.
        let input = format!("a{}\nb{}", ChatState::MARK, ChatState::MARK);
        let rows = input_layout(
            &input,
            &[
                Chip::Paste("l1\nl2\nl3\nl4".to_owned()),
                Chip::Paste("m1\nm2\nm3\nm4\nm5".to_owned()),
            ],
            40,
            &DARK,
        );
        let rendered: Vec<String> = rows
            .iter()
            .map(|row| {
                row.line
                    .spans
                    .iter()
                    .map(|span| span.content.to_string())
                    .collect()
            })
            .collect();
        assert!(rendered[0].contains(" ▣1 4L "), "{rendered:?}");
        assert!(rendered[1].contains(" ▣2 5L "), "{rendered:?}");
    }

    #[test]
    fn a_chip_never_splits_across_rows() {
        // The chip sits exactly past the wrap edge: it moves whole to
        // the next row rather than splitting.
        let marked = format!("wordy {}", ChatState::MARK);
        let layout = input_layout(&marked, &[Chip::Paste("x\ny".to_owned())], 12, &DARK);
        assert_eq!(layout.len(), 2, "the word's row, then the chip alone");
        let chip: String = layout[1]
            .line
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(chip, "   ▣1 2L ");
        // The boundary binds to the earlier row, as with a newline; one
        // step on and the cursor has crossed the whole chip.
        assert_eq!(cursor_at_rows(&layout, 6), Some((0, 6)));
        assert_eq!(cursor_at_rows(&layout, 7), Some((1, 7)), "past the chip");
    }

    #[test]
    fn attachment_chips_render_inline_where_they_were_pasted() {
        let input = format!("before{} after", ChatState::MARK);
        let rows = input_layout(
            &input,
            &[Chip::Paste("l1\nl2\nl3\nl4\nl5".to_owned())],
            40,
            &DARK,
        );
        // One row, text and chip in prompt order: the chip costs no row
        // of its own and accounts for its one source character.
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_chars, 13);
        let rendered: String = rows[0]
            .line
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(rendered, "❯ before ▣1 5L  after");
        let chip = rows[0]
            .line
            .spans
            .iter()
            .find(|span| span.content.contains("▣1 5L"))
            .expect("the chip renders");
        assert_eq!(chip.style.fg, Some(DARK.info), "the label reads as content");
        assert_eq!(
            chip.style.bg,
            Some(DARK.surface),
            "the label sits on a card"
        );
        // The cursor crosses the seven-cell chip in one step: before it
        // on its first cell, after it on the following character.
        assert_eq!(cursor_at_rows(&rows, 6), Some((0, 6)));
        assert_eq!(cursor_at_rows(&rows, 7), Some((0, 13)));
    }

    /// Dropped whitespace leaves the mapping whole: the wrapper skips
    /// row-leading and overflowing whitespace runs on the display, but
    /// their source characters stay counted, so every cursor offset,
    /// the tail's included, lands on a row and the input renders past
    /// the eight-row cap.
    #[test]
    fn the_input_maps_and_renders_when_whitespace_drops() {
        let mut app = chat_app();
        // A leading space starts a row, so the wrapper drops it; the
        // rest wraps past the eight-row cap.
        app.chat.input = format!(" {}", "lorem ".repeat(60));
        app.chat.cursor = app.chat.input.chars().count();

        let layout = input_layout(&app.chat.input, &[], 36, &DARK);
        assert!(layout.len() > 8, "past the cap: {}", layout.len());
        for offset in 0..=app.chat.cursor {
            assert!(
                cursor_at_rows(&layout, offset).is_some(),
                "offset {offset} maps nowhere"
            );
        }
        assert_eq!(
            cursor_at_rows(&layout, app.chat.cursor).map(|(row, _)| row),
            Some(layout.len() - 1),
            "the tail cursor sits on the last row"
        );

        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
    }

    #[test]
    fn overscroll_clamps_so_pgdown_answers_at_once() {
        let mut app = chat_app();
        // Content taller than the viewport: there is a real range.
        app.transcript
            .push_user(&format!("{} end", "word ".repeat(200)), Vec::new());

        // Way past the top: the first draw pulls the offset back into
        // the content's range.
        app.chat.scroll = 50;
        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let clamped = app.chat.scroll;
        assert!(clamped > 0 && clamped < 50, "clamped in-range: {clamped}");

        // One PageDown now moves the visible window by the whole tick,
        // no stranded surplus to burn first.
        app.chat.scroll_by(-3);
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert_eq!(app.chat.scroll, clamped - 3);
    }

    #[test]
    fn the_scroll_rail_shows_only_while_viewing_history() {
        let mut app = chat_app();
        // The banner alone fits the harness's viewport: no rail, and
        // its column stays blank.
        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert!(app.transcript_view.rail.is_none());
        let buffer = terminal.backend().buffer();
        assert!(
            (0..buffer.area.height).all(|y| buffer[(38, y)].symbol() != "▐"),
            "no rail on a fitting transcript"
        );

        // A wall of text overflows, but the live tail is the default
        // reading position: the rail stays off there.
        app.transcript
            .push_user(&format!("{} end", "word ".repeat(200)), Vec::new());
        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert!(app.transcript_view.rail.is_none(), "off at the tail");
        let buffer = terminal.backend().buffer();
        assert!(
            (0..buffer.area.height).all(|y| buffer[(38, y)].symbol() != "▐"),
            "no rail at the tail"
        );

        // One step into the history brings it in, on the last margin
        // column and running the transcript's whole height.
        app.chat.scroll = 1;
        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let rail = app.transcript_view.rail.expect("the rail draws in history");
        assert_eq!(rail.area.x, 38, "flush with the right margin");
        assert!(rail.total > rail.visible);
        let buffer = terminal.backend().buffer();
        let cells: Vec<&str> = (rail.area.y..rail.area.y + rail.area.height)
            .map(|y| buffer[(rail.area.x, y)].symbol())
            .collect();
        assert!(
            cells.iter().all(|symbol| *symbol == "▐"),
            "the track draws: {cells:?}"
        );
    }

    #[test]
    fn the_scrollbar_toggle_keeps_the_rail_off() {
        let mut app = chat_app();
        app.transcript
            .push_user(&format!("{} end", "word ".repeat(200)), Vec::new());
        app.chat.scroll = 1;
        app.options.scrollbar = false;
        let backend = TestBackend::new(40, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert!(app.transcript_view.rail.is_none());
        let buffer = terminal.backend().buffer();
        assert!(
            (0..buffer.area.height).all(|y| buffer[(38, y)].symbol() != "▐"),
            "the margin stays bare with the scrollbar off"
        );
    }

    #[test]
    fn the_rail_thumb_follows_the_visible_window() {
        let mut app = chat_app();
        app.transcript
            .push_user(&format!("{} end", "word ".repeat(300)), Vec::new());
        let draw = |app: &mut App| {
            let backend = TestBackend::new(40, 12);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| render(app, frame)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            (app.transcript_view.rail, buffer)
        };
        let thumb_rows = |buffer: &ratatui::buffer::Buffer,
                          rail: &crate::app::selection::ScrollRail| {
            (rail.area.y..rail.area.y + rail.area.height)
                .filter(|y| buffer[(rail.area.x, *y)].style().fg == Some(DARK.text3))
                .collect::<Vec<_>>()
        };
        // Just into the history, the thumb sits low on the track.
        app.chat.scroll = 1;
        let (rail, buffer) = draw(&mut app);
        let rail = rail.expect("the rail draws in history");
        assert!(
            thumb_rows(&buffer, &rail).first().copied() > Some(rail.area.y + 1),
            "the thumb starts low"
        );
        // At the head, it reaches the top.
        app.chat.scroll = 1000;
        let (rail, buffer) = draw(&mut app);
        let rail = rail.expect("the rail draws in history");
        assert_eq!(
            thumb_rows(&buffer, &rail).first().copied(),
            Some(rail.area.y),
            "the thumb reaches the head"
        );
        // A drag that reaches the tail keeps the rail on until release,
        // the thumb on the track's bottom.
        app.chat.scroll = 0;
        app.rail_drag = true;
        let (rail, buffer) = draw(&mut app);
        let rail = rail.expect("the rail survives the drag");
        assert_eq!(
            thumb_rows(&buffer, &rail).last().copied(),
            Some(rail.area.y + rail.area.height - 1),
            "the thumb ends at the tail"
        );
        app.rail_drag = false;
    }

    #[test]
    fn a_multi_line_input_renders_every_line_and_caps_at_the_tail() {
        let mut app = chat_app();
        app.chat.insert_str("alpha\nbeta\ngamma");
        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        for word in ["alpha", "beta", "gamma"] {
            assert!(screen.contains(word), "{word} visible: {screen}");
        }

        // A wall of text caps the box and shows the tail by the cursor.
        app.chat.insert_str(&"more\n".repeat(12));
        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(screen.contains("more"), "{screen}");
        assert!(!screen.contains("alpha"), "the head scrolled out: {screen}");
    }

    /// A markdown link in a response becomes clickable cells on the
    /// drawn frame: the label's exact columns and the URL beside them.
    #[test]
    fn a_markdown_link_lands_on_its_label_cells() {
        let mut app = chat_app();
        app.transcript.apply(&crate::events::OwnedEvent::TextDelta(
            "see [the docs](https://example.com/x) now".into(),
        ));
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let view = &app.transcript_view;
        let link = view.links.first().cloned().expect("the link is clickable");
        assert_eq!(link.url, "https://example.com/x");
        let row = (link.area.y - view.area.y) as usize;
        let covered: String = view.rows[row]
            .chars()
            .skip((link.area.x - view.area.x) as usize)
            .take(link.area.width as usize)
            .collect();
        assert_eq!(covered, "the docs");
        assert_eq!(
            view.link_at(link.area.x + 1, link.area.y),
            Some("https://example.com/x"),
            "a cell inside the label opens the URL"
        );
        assert_eq!(
            view.link_at(link.area.x + link.area.width + 1, link.area.y),
            None,
            "a cell past the label opens nothing"
        );

        // A second frame reuses the block from the wrap cache: the
        // cached cells keep their link.
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        assert_eq!(
            app.transcript_view.links.first().cloned(),
            Some(link),
            "a cached block stays clickable"
        );
    }

    #[test]
    fn a_blank_row_separates_a_tool_run_from_the_reply() {
        let mut app = chat_app();
        app.transcript.push_user("investigate", Vec::new());
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallStart {
                id: "c1".into(),
                name: "bash".into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallArgsDelta {
                id: "c1".into(),
                delta: "{\"command\":\"cargo test\"}".into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolResult {
                id: "c1".into(),
                content: "ok".into(),
                is_error: false,
                code: Some(0),
            });
        app.transcript.apply(&crate::events::OwnedEvent::TextDelta(
            "I've gone through it.".into(),
        ));

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let tool_row = (0..buffer.area.height)
            .find(|y| row_text(*y).contains("Ran cargo test"))
            .expect("tool row visible");
        let reply_row = (tool_row..buffer.area.height)
            .find(|y| row_text(*y).contains("gone through"))
            .expect("reply row visible");
        // Exactly one blank row between the ⌁ line and the response.
        assert_eq!(reply_row, tool_row + 2, "one blank row in between");
    }

    #[test]
    fn a_multi_line_prompt_keeps_its_lines() {
        let mut app = chat_app();
        app.transcript.push_user("alpha\nbeta\ngamma", Vec::new());

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let rows: Vec<String> = (0..buffer.area.height)
            .map(row_text)
            .map(|row| row.trim().to_owned())
            .collect();
        assert!(
            rows.contains(&"╭───────╮".to_owned()),
            "a rounded frame opens the bubble: {rows:?}"
        );
        assert!(
            rows.contains(&"│ alpha │".to_owned())
                && rows.contains(&"│ beta  │".to_owned())
                && rows.contains(&"│ gamma │".to_owned()),
            "each source line keeps its own row: {rows:?}"
        );
        assert!(
            rows.contains(&"╰───────╯".to_owned()),
            "the frame closes under the last line: {rows:?}"
        );
    }

    #[test]
    fn lines_that_fit_pass_through_without_space_normalization() {
        let line = Line::from("a     b");
        let rows = wrap_line(&line, 10);
        assert_eq!(rows.len(), 1);
        let text: String = rows[0]
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(text, "a     b", "the space run survives");
    }

    #[test]
    fn table_wraps_keep_their_columns_aligned() {
        let mut app = chat_app();
        app.transcript.push_user("what skills", Vec::new());
        // A trigger long enough to wrap inside its column at this
        // terminal width: continuation rows must stay inside the
        // column, not fall back to the row start.
        app.transcript.apply(&OwnedEvent::TextDelta(
            "name | trigger\n--- | ---\ncommit-message | How to write a good commit message and keep it tidy".into(),
        ));

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let continuation = (0..buffer.area.height)
            .map(row_text)
            .find(|row| row.contains("keep it tidy"))
            .expect("the wrapped cell visible");
        // The continuation sits inside the trigger column, indented past
        // the name column's width.
        let indent = continuation.find("keep").unwrap();
        assert!(indent > 14, "indented under its column: {continuation}");
    }

    #[test]
    fn an_empty_session_never_enters_viewing_history() {
        let mut app = chat_app();
        app.chat.scroll = 3;

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        // Nothing to scroll to: the offset clamps away on the draw.
        assert_eq!(app.chat.scroll, 0);
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(!screen.contains("viewing history"), "{screen}");
    }

    #[test]
    fn a_long_prompt_wraps_and_shows_its_tail() {
        let mut app = chat_app();
        let long = format!("{}end", "word ".repeat(30));
        app.chat.insert_str(&long);

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        // The whole prompt is visible, tail included, nothing clips.
        assert!(screen.contains("end"), "{screen}");
        // The box grew to the wrapped height: six-ish rows of content.
        assert!(
            input_rows(&long, &[], 40, &DARK) > 3,
            "one wrapped line, taller box"
        );
    }

    #[test]
    fn the_input_box_grows_exactly_when_the_render_wraps() {
        // The height math and the render must wrap at the same width. A
        // prompt one or two cells past the render's wrap point used to
        // reserve a one-row box and clip its tail, cursor and text
        // hidden below, until further typing pushed past the height
        // math's own wrap point.
        let mut app = chat_app();
        // 36 chars: one row by the height math's wrap (36), two by the
        // render's old, narrower one (34).
        let prompt = format!("{} tail", "a".repeat(31));
        app.chat.insert_str(&prompt);

        let backend = TestBackend::new(40, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol().to_owned()))
            .collect();
        assert!(
            screen.contains("tail"),
            "the whole prompt is visible: {screen}"
        );
    }

    #[test]
    fn a_bash_call_renders_effect_summaries_with_icons() {
        let mut app = chat_app();
        app.transcript.push_user("investigate", Vec::new());
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallStart {
                id: "c1".into(),
                name: "bash".into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallArgsDelta {
                id: "c1".into(),
                delta: r#"{"command":"cat a.rs b.rs && rm old.rs"}"#.into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolResult {
                id: "c1".into(),
                content: "ok".into(),
                is_error: false,
                code: Some(0),
            });

        let screen = draw_screen(&mut app);
        assert!(
            screen.contains("▤ Read 2 files · a.rs, b.rs"),
            "read summary: {screen}"
        );
        assert!(
            screen.contains("⊗ Removed old.rs"),
            "remove summary: {screen}"
        );
        assert!(
            !screen.contains("Ran cat"),
            "raw command replaced: {screen}"
        );
        assert!(
            !screen.contains("[0]"),
            "success hides the exit code: {screen}"
        );
    }

    #[test]
    fn a_bash_summary_row_cuts_and_right_aligns_the_exit_code() {
        let args = r#"{"command":"cat a b c d e f"}"#;
        let rows = crate::ui::pane::tool_rows(
            args,
            Some(false),
            Some(1),
            40,
            &DARK,
            &crate::icons::UNICODE,
        );
        assert_eq!(rows.len(), 1);
        let drawn: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            drawn.starts_with("        ▤ Read 6 files"),
            "one tab left inset: {drawn:?}"
        );
        assert!(drawn.ends_with("[1]"), "{drawn}");
        let width: usize = rows[0]
            .spans
            .iter()
            .map(|span| span.content.to_string().width())
            .sum();
        assert_eq!(
            width, 32,
            "one tab right inset before the pane edge: {drawn}"
        );

        let success = crate::ui::pane::tool_rows(
            args,
            Some(true),
            Some(0),
            40,
            &DARK,
            &crate::icons::UNICODE,
        );
        let drawn: String = success[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(!drawn.contains("[0]"), "success hides the code: {drawn}");
    }

    /// An elevated row carries its trailing word inside the same
    /// left and right insets as every other work-log row. A nonzero
    /// exit code keeps its right edge, so the row fits the wrap width
    /// and is never re-wrapped without its left inset.
    #[test]
    fn an_elevated_failed_row_keeps_its_insets_and_the_exit_mark() {
        let args = r#"{"command":"sudo rm -rf /tmp/x"}"#;
        for width in [40usize, 60, 80] {
            let rows = crate::ui::pane::tool_rows(
                args,
                Some(false),
                Some(1),
                width,
                &DARK,
                &crate::icons::UNICODE,
            );
            assert_eq!(rows.len(), 1);
            let drawn: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
            assert!(
                drawn.starts_with("        "),
                "one tab left inset at {width}: {drawn:?}"
            );
            assert!(
                drawn.contains("Removed") && drawn.contains(" · elevated"),
                "the elevated row keeps its label and word: {drawn:?}"
            );
            assert!(
                drawn.ends_with("[1]"),
                "the exit mark stays on the row: {drawn:?}"
            );
            let drawn_width: usize = rows[0]
                .spans
                .iter()
                .map(|span| span.content.as_ref().width())
                .sum();
            let inset = 8;
            assert_eq!(
                drawn_width,
                width - inset,
                "one tab both sides at {width}: {drawn:?}"
            );
        }
    }

    #[test]
    fn a_multi_action_bash_call_puts_the_code_on_its_last_row() {
        let args = r#"{"command":"cat a.rs && rm old.rs"}"#;
        let rows = crate::ui::pane::tool_rows(
            args,
            Some(true),
            Some(4),
            60,
            &DARK,
            &crate::icons::UNICODE,
        );
        assert_eq!(rows.len(), 2);
        let first: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
        let second: String = rows[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(first.contains("Read a.rs"), "{first}");
        assert!(!first.contains("[4]"), "code once: {first}");
        assert!(second.contains("Removed old.rs"), "{second}");
        assert!(second.trim_end().ends_with("[4]"), "{second}");
    }

    #[test]
    fn a_single_file_row_mutes_the_file_after_the_action() {
        let rows = crate::ui::pane::tool_rows(
            r#"{"command":"cat a.rs"}"#,
            Some(true),
            Some(0),
            60,
            &DARK,
            &crate::icons::UNICODE,
        );
        let line = &rows[0];
        let label = line
            .spans
            .iter()
            .find(|span| span.content == "Read")
            .expect("the action label");
        let file = line
            .spans
            .iter()
            .find(|span| span.content == "a.rs")
            .expect("the file detail");
        assert_eq!(label.style.fg, Some(DARK.text2), "action ink");
        assert_eq!(file.style.fg, Some(DARK.text3), "muted file ink");
    }

    #[test]
    fn a_tool_row_cuts_at_the_width_and_right_aligns_the_code() {
        let mut app = chat_app();
        app.transcript.push_user("investigate", Vec::new());
        let long = "x".repeat(100);
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallStart {
                id: "c1".into(),
                name: "bash".into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallArgsDelta {
                id: "c1".into(),
                delta: format!("{{\"command\":\"{long}\"}}"),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolResult {
                id: "c1".into(),
                content: "exit code 1".into(),
                is_error: true,
                code: Some(1),
            });

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let row = (0..buffer.area.height)
            .map(row_text)
            .find(|row| row.trim_start().starts_with("❯ Ran ") && row.contains('…'))
            .expect("the command cut to the row");
        assert!(row.trim_end().ends_with("[1]"), "code at the end: {row}");
        // One tab of right inset inside the transcript column, plus the
        // pane's own right text margins. Count chars, not bytes: the
        // ellipsis is multi-byte and must not shift the edge.
        let code_end = row[..row.rfind("[1]").unwrap()].chars().count() + "[1]".len();
        let trailing = buffer.area.width as usize - code_end;
        assert_eq!(trailing, 11, "one tab of air after the code: {row}");
    }

    #[test]
    fn a_multiline_command_still_right_aligns_the_code() {
        let command = format!("python3 - <<'EOF'\n{}EOF", "print(1)\n".repeat(20));
        // The wire carries the newlines escaped, as JSON requires.
        let args = format!(r#"{{"command": "{}"}}"#, command.replace('\n', "\\n"));
        let line = crate::ui::pane::tool_rows(
            &args,
            Some(false),
            Some(1),
            60,
            &DARK,
            &crate::icons::UNICODE,
        )
        .remove(0);
        let drawn: usize = line
            .spans
            .iter()
            .map(|span| span.content.to_string().width())
            .sum();
        assert_eq!(drawn, 52, "one tab on each side of the row: {line:?}");
    }

    /// A multi-line command reaches the intent filter with its newlines
    /// intact. Flattening it first turns the next line's `sed` into an
    /// operand of the previous `head`, so the row would read `sed`.
    #[test]
    fn a_multiline_command_is_summarized_with_its_command_boundaries() {
        let command = "rg -n 'Kind::ToolRun' crates/rhema-code/src/ui/pane.rs | head -40\nsed -n '720,800p' crates/rhema-code/src/ui/pane.rs\nsed -n '230,330p' crates/rhema-code/src/ui/pane.rs";
        let args = serde_json::json!({ "command": command }).to_string();
        let rows = crate::ui::pane::tool_rows(
            &args,
            Some(true),
            Some(0),
            80,
            &DARK,
            &crate::icons::UNICODE,
        );
        // the grep keeps its own row, the two seds group under one read
        assert_eq!(
            rows.len(),
            2,
            "the grep stands alone, the reads group: {rows:?}"
        );
        let grep: String = rows[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            grep.contains("Grepped 'Kind::ToolRun' in crates/rhema-code/src/ui/pane.rs"),
            "{grep}"
        );
        let drawn: String = rows[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            drawn.contains("Read crates/rhema-code/src/ui/pane.rs"),
            "{drawn}"
        );
        assert!(
            !drawn.contains("sed"),
            "the next command is not a file: {drawn}"
        );
    }

    #[test]
    fn empty_assistant_noise_between_tools_stays_tight() {
        let mut app = chat_app();
        app.transcript.push_user("investigate", Vec::new());
        for (id, command) in [("c1", "cargo test"), ("c2", "cargo build")] {
            app.transcript
                .apply(&crate::events::OwnedEvent::ToolCallStart {
                    id: id.into(),
                    name: "bash".into(),
                });
            app.transcript
                .apply(&crate::events::OwnedEvent::ToolCallArgsDelta {
                    id: id.into(),
                    delta: format!("{{\"command\":\"{command}\"}}"),
                });
            app.transcript
                .apply(&crate::events::OwnedEvent::ToolResult {
                    id: id.into(),
                    content: "ok".into(),
                    is_error: false,
                    code: Some(0),
                });
            // Models emit empty text parts between calls.
            app.transcript
                .apply(&crate::events::OwnedEvent::TextDelta("\n".into()));
        }

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let first = (0..buffer.area.height)
            .find(|y| row_text(*y).contains("Ran cargo test"))
            .expect("first tool row visible");
        let second = (first..buffer.area.height)
            .find(|y| row_text(*y).contains("Ran cargo build"))
            .expect("second tool row visible");
        // Tool lines sit tight: the model's empty text parts between
        // calls render as nothing.
        assert_eq!(second, first + 1, "no blank row between the calls");
    }

    /// Draws and returns the whole screen as one string.
    fn draw_screen(app: &mut App) -> String {
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_late_result_mark_rerenders_its_cached_block() {
        let mut app = chat_app();
        app.transcript.push_user("investigate", Vec::new());
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallStart {
                id: "c1".into(),
                name: "bash".into(),
            });
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolCallArgsDelta {
                id: "c1".into(),
                delta: "{\"command\":\"cargo test\"}".into(),
            });
        // A response behind the call: the result lands on a block that
        // is not the render's tail.
        app.transcript
            .apply(&crate::events::OwnedEvent::TextDelta("meanwhile".into()));
        let before = draw_screen(&mut app);
        assert!(before.contains("investigate"), "{before}");
        assert!(before.contains("Ran cargo test"), "{before}");
        assert!(!before.contains("[1]"), "unresolved: {before}");
        assert_eq!(app.transcript_cache.blocks.len(), 3);

        // The result mutates a line under the cache: the watermark must
        // retire the block, not serve the stale rows.
        app.transcript
            .apply(&crate::events::OwnedEvent::ToolResult {
                id: "c1".into(),
                content: "exit code 1".into(),
                is_error: true,
                code: Some(1),
            });
        let after = draw_screen(&mut app);
        assert!(after.contains("investigate"), "{after}");
        assert!(after.contains("[1]"), "the mark lands: {after}");
    }

    #[test]
    fn a_markdown_block_renders_through_the_cache() {
        let mut app = chat_app();
        app.transcript
            .push_markdown("name | trigger\n--- | ---\nfmt | format code".to_string());
        let first = draw_screen(&mut app);
        assert!(
            first.contains("name") && first.contains("trigger"),
            "{first}"
        );
        assert!(first.contains("fmt"), "{first}");
        // A second frame draws from the cache and must not lose the block.
        let second = draw_screen(&mut app);
        assert_eq!(first, second, "the cached frame draws identically");
    }

    #[test]
    fn a_blank_row_separates_a_reply_from_the_next_prompt() {
        let mut app = chat_app();
        app.transcript.push_user("alpha", Vec::new());
        app.transcript
            .apply(&crate::events::OwnedEvent::TextDelta("beta reply".into()));
        app.transcript.push_user("gamma", Vec::new());

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let alpha_row = (0..buffer.area.height)
            .find(|y| row_text(*y).contains("alpha"))
            .expect("first prompt visible");
        let alpha_bottom = (alpha_row..buffer.area.height)
            .find(|y| row_text(*y).contains('╰'))
            .expect("the bubble closes");
        let beta_row = (alpha_bottom..buffer.area.height)
            .find(|y| row_text(*y).contains("beta reply"))
            .expect("reply visible");
        let gamma_top = (beta_row..buffer.area.height)
            .find(|y| row_text(*y).contains('╭'))
            .expect("second prompt visible");
        // Every block breathes: one blank row under the bubble, one
        // after the reply.
        assert_eq!(beta_row, alpha_bottom + 2, "a blank row after the bubble");
        assert_eq!(gamma_top, beta_row + 2, "one blank row after the reply");
    }

    #[test]
    fn a_prompt_renders_as_a_right_aligned_bubble() {
        let mut app = chat_app();
        // One unbroken run wraps at the bubble's content width, so the
        // widest row fills the cap exactly.
        app.transcript.push_user(&"x".repeat(160), Vec::new());

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let rows: Vec<String> = (0..buffer.area.height).map(row_text).collect();
        let top = rows
            .iter()
            .position(|row| row.contains('╭'))
            .expect("the frame opens");
        let start = rows[top].chars().position(|c| c == '╭').unwrap();
        let end = rows[top].chars().position(|c| c == '╮').unwrap();
        // The bubble hugs the transcript's right edge: 56 cells wide,
        // drawn one cell in from the pane's left edge.
        assert_eq!(end + 1, 57, "flush right: {:?}", rows[top]);
        assert!(
            rows[top][..start].trim().is_empty(),
            "only the right-aligned pad leads: {:?}",
            rows[top]
        );
        // A long prompt stops at three quarters of the column.
        let bubble_width = end - start + 1;
        assert_eq!(bubble_width, 56 * 3 / 4, "capped at 3/4");
        // Nothing carries a fill of its own: the bubble is ink on the
        // page, every cell, text, frame, pads, on the well.
        let body_row = top + 1;
        for x in start as u16..57 {
            assert_eq!(
                buffer[(x, body_row as u16)].style().bg,
                Some(DARK.sunken),
                "cell {x} of the body sits on the well"
            );
        }
        assert_eq!(
            buffer[(start as u16, top as u16)].style().bg,
            Some(DARK.sunken),
            "the ╭ sits on the well"
        );
    }

    /// `background: native` hands the page fills to the terminal, and
    /// the bubble keeps them handed: every cell stays on the
    /// terminal's own ground, the reader's words framed but not
    /// papered over, the card is a `background: rhema` device.
    #[test]
    fn a_prompt_bubble_keeps_the_ground_under_a_native_background() {
        let mut app = chat_app();
        app.options.background = crate::palette::Background::Native;
        app.theme = app.options.resolved_theme();
        app.transcript.push_user("hi", Vec::new());
        assert!(app.theme.is_native());

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let top = (0..buffer.area.height)
            .find(|y| row_text(*y).contains('╭'))
            .expect("the frame opens");
        let start = row_text(top).chars().position(|c| c == '╭').unwrap() as u16;
        // The body, the frame, and the page around them: all Reset.
        let body = &buffer[(1 + start + 1, top + 1)];
        assert_eq!(
            body.style().bg,
            Some(ratatui::style::Color::Reset),
            "the bubble keeps the terminal's ground"
        );
        assert_eq!(
            buffer[(start, top)].style().bg,
            Some(ratatui::style::Color::Reset),
            "the ╭ is not painted"
        );
        assert_eq!(
            buffer[(1, top)].style().bg,
            Some(ratatui::style::Color::Reset),
            "the page stays the terminal's own"
        );
    }

    #[test]
    fn a_short_prompt_bubble_hugs_its_text() {
        let mut app = chat_app();
        app.transcript.push_user("hi", Vec::new());

        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(&mut app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_text = |y: u16| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let rows: Vec<String> = (0..buffer.area.height).map(row_text).collect();
        let top = rows
            .iter()
            .position(|row| row.contains('╭'))
            .expect("the frame opens");
        let start = rows[top].chars().position(|c| c == '╭').unwrap();
        let end = rows[top].chars().position(|c| c == '╮').unwrap();
        // Two content cells and the frame's four: the bubble does not
        // stretch to the cap for short text.
        assert_eq!(end - start + 1, 6, "{:?}", rows[top]);
        assert!(rows[top + 1].contains("│ hi │"), "{:?}", rows[top + 1]);
    }

    /// Every card corner must anchor on the cell its arc glyph draws:
    /// the window pass drawing one row the canvas never counted would
    /// shift the glyphs under the card pieces, the background image a
    /// line above the frame.
    fn cards_sit_on_their_glyphs(why: &str, app: &mut App) {
        let corners = [
            (crate::term_image::Corner::TopLeft.sprite_id(), "╭"),
            (crate::term_image::Corner::TopRight.sprite_id(), "╮"),
            (crate::term_image::Corner::BottomLeft.sprite_id(), "╰"),
            (crate::term_image::Corner::BottomRight.sprite_id(), "╯"),
        ];
        let notice = crate::term_image::NOTICE_SPRITE_OFFSET;
        let backend = TestBackend::new(80, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        for piece in &app.bubble_pieces {
            let want = corners
                .iter()
                .find(|(id, _)| piece.sprite == *id || piece.sprite == *id + notice)
                .map(|(_, glyph)| *glyph);
            let Some(want) = want else { continue };
            let got = buffer[(piece.col, piece.row)].symbol().to_owned();
            assert_eq!(
                got, want,
                "{why}: corner sprite {} at ({}, {}) sits on {got:?}",
                piece.sprite, piece.col, piece.row
            );
        }
    }

    #[test]
    fn a_block_after_a_notice_draws_tight_and_its_card_follows() {
        let mut app = chat_app();
        app.graphics = true;
        app.transcript
            .push_user("line one\nline two\nline three", Vec::new());
        app.transcript
            .apply(&crate::events::OwnedEvent::TextDelta("a response".into()));
        cards_sit_on_their_glyphs("before the notice", &mut app);

        // The notice sits tight under the response, no separator blank
        // above it, and the next bubble sits tight under the notice the
        // same way. Pushing a phantom blank there drew every row below
        // it one line lower than the card math recorded.
        app.transcript.push_notice("retrying");
        cards_sit_on_their_glyphs("the notice alone", &mut app);

        app.transcript
            .push_user("line one\nline two\nline three", Vec::new());
        cards_sit_on_their_glyphs("the bubble after the notice", &mut app);

        app.transcript.apply(&crate::events::OwnedEvent::TextDelta(
            "another response".into(),
        ));
        cards_sit_on_their_glyphs("the response after that bubble", &mut app);
    }
}

/// The MCP page lists the servers with their transport, the muted
/// mark, the skip notice, and the empty state; every server row and
/// the add row register click targets.
#[test]
fn the_mcp_page_lists_the_servers_and_their_marks() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Mcp;
    settings.mcp = vec![
        crate::screens::McpServerRow {
            name: "atlassian".into(),
            transport: Some("stdio"),
            description: "Jira and Confluence".into(),
            disabled: true,
            notice: None,
        },
        crate::screens::McpServerRow {
            name: "broken".into(),
            transport: None,
            description: "both transports named".into(),
            disabled: false,
            notice: Some(
                "mcp server `broken` skipped: `command` and `url` are exclusive; pick one".into(),
            ),
        },
    ];

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("atlassian · stdio  muted"), "{text}");
    assert!(text.contains("broken · unresolvable"), "{text}");
    assert!(
        text.contains("Jira and Confluence"),
        "the selected row's description: {text}"
    );
    assert!(
        !text.contains("both transports named"),
        "an unselected row keeps its description folded: {text}"
    );
    assert!(
        !text.contains("mcp server `broken` skipped"),
        "an unselected row keeps its notice folded: {text}"
    );
    // The broken server under the cursor shows its description and the
    // notice that says what the assembly does about it.
    settings.row = 1;
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("both transports named"),
        "the selected row's description: {text}"
    );
    assert!(
        !text.contains("Jira and Confluence"),
        "the row that lost the cursor folds again: {text}"
    );
    assert!(
        text.contains("mcp server `broken` skipped"),
        "the notice shows under the selected row: {text}"
    );
    assert!(text.contains("+ Add a server..."), "the add row: {text}");
    assert!(
        text.contains("enter toggles · d removes"),
        "the footer hints follow the selected server: {text}"
    );
    // Every sidebar row plus the two server rows and the add row are
    // clickable.
    assert_eq!(
        hits.len(),
        settings.sections().len() + 3,
        "sidebar, page, and add rows register: {hits:?}"
    );

    // An empty profile names the fact and the way out.
    settings.mcp.clear();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text = (0..24)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("no servers in this sandbox"), "{text}");
    assert!(
        text.contains("the add row below installs one"),
        "the empty state nudges at the add row: {text}"
    );
}
/// The response bullet marks the turn's closing message only: the
/// model's mid-turn narration between tool runs goes unmarked, so the
/// bullet singles out the answer the turn ends on. While a response
/// streams with no tool call behind it, it may yet close the turn and
/// keeps the bullet until one lands.
#[test]
fn the_response_bullet_marks_the_closing_message() {
    let theme = DARK;
    let tool = crate::transcript::Line::ToolCall {
        id: "1".into(),
        name: "bash".into(),
        args: "ls".into(),
        ok: Some(true),
        code: Some(0),
        job_id: None,
    };
    let closing_only = |lines: &[crate::transcript::Line]| {
        let blocks = pane::partition(lines);
        let mut marked: Vec<usize> = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            if block.kind != pane::Kind::Response {
                continue;
            }
            let (rows, ..) = pane::render_block(lines, block, &theme, 120, &crate::icons::UNICODE);
            if rows[0]
                .spans
                .first()
                .is_some_and(|span| span.content.contains('●'))
            {
                marked.push(index);
            }
        }
        marked
    };

    // narration, tool run, closing answer: only the last block is marked
    let lines = vec![
        crate::transcript::Line::Assistant("Checking the tree first.".into()),
        tool.clone(),
        crate::transcript::Line::Assistant("The tree is clean.".into()),
    ];
    assert_eq!(closing_only(&lines), vec![2], "only the closer carries it");

    // a lone reply is its own closer
    let lines = vec![crate::transcript::Line::Assistant("Done.".into())];
    assert_eq!(closing_only(&lines), vec![0]);

    // a turn that ends on a tool run marks nothing
    let lines = vec![
        crate::transcript::Line::Assistant("Running.".into()),
        tool.clone(),
    ];
    assert!(closing_only(&lines).is_empty());

    // a job notification between the narration and the run does not
    // end the turn: the narration stays unmarked
    let lines = vec![
        crate::transcript::Line::Assistant("Watching the job.".into()),
        crate::transcript::Line::Notification("Background job a finished.".into()),
        tool,
    ];
    assert!(
        closing_only(&lines).is_empty(),
        "{:?}",
        closing_only(&lines)
    );
}

/// A session notification renders as its own card: the shared bubble
/// frame, hugging the left edge, neither the prompt's right rail nor
/// the response's bullet, and named by the neutral fill, not the
/// accent.
#[test]
fn a_notification_renders_as_a_left_aligned_card() {
    let theme = DARK;
    let lines = vec![crate::transcript::Line::Notification(
        "Background job abc (\"npm run dev\") has finished (exit 0).".to_owned(),
    )];
    let blocks = pane::partition(&lines);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].kind, pane::Kind::Notification);
    // Wide enough that the sentence fits one padded row whole.
    let (rows, bubbles, _) =
        pane::render_block(&lines, &blocks[0], &theme, 200, &crate::icons::UNICODE);
    let geometry = bubbles[0];
    assert_eq!(geometry.left, 0, "the card hugs the left edge");
    assert_eq!(geometry.fill, pane::CardFill::Notice);
    assert!(rows[0].spans.iter().any(|s| s.content.contains('╭')));
    let flat: String = rows
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    assert!(
        flat.contains("has finished (exit 0)"),
        "the card carries the line: {flat}"
    );
    // Narrow, the card still frames: the sentence wraps, the glyphs hold.
    let (narrow, _, _) = pane::render_block(&lines, &blocks[0], &theme, 40, &crate::icons::UNICODE);
    assert!(narrow[0].spans.iter().any(|s| s.content.contains('╭')));
    assert!(narrow.len() > 2, "the body wrapped: {}", narrow.len());
}

/// A notification carries a whole shell script: the card flattens its
/// line breaks to spaces, so the words stay apart and the frame holds.
#[test]
fn a_multiline_notification_renders_on_one_row() {
    let text = "Background job abc (\"set -e\ncargo build\") has finished (exit 0).";
    let (rows, _) = pane::render_notification(text, &DARK, 200);
    let flat: String = rows
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(flat.contains("set -e cargo build"), "{flat}");
    assert!(
        !flat.contains("set -ecargo"),
        "the words stay apart: {flat}"
    );
    assert_eq!(rows.len(), 3, "cap, one body row, foot: {flat}");
}

/// A run of finishes coalesces into one block, one stacked card per
/// finish, the tick's joined prompt tells the model once, the
/// transcript shows the same count.
#[test]
fn a_run_of_notifications_is_one_block_of_stacked_cards() {
    let theme = DARK;
    let lines = vec![
        crate::transcript::Line::Notification(
            "Background job abc (\"a\") has finished (exit 0).".to_owned(),
        ),
        crate::transcript::Line::Notification(
            "Background job def (\"b\") has finished with an error (exit 1).".to_owned(),
        ),
    ];
    let blocks = pane::partition(&lines);
    assert_eq!(blocks.len(), 1, "both cards sit in one block");
    assert_eq!(blocks[0].start, 0);
    assert_eq!(blocks[0].end, 2);
    let (_, bubbles, _) =
        pane::render_block(&lines, &blocks[0], &theme, 80, &crate::icons::UNICODE);
    assert_eq!(bubbles.len(), 2, "one card per finish");
    assert!(bubbles.iter().all(|geometry| geometry.left == 0));
}

/// The web search page draws one line per provider and exactly one
/// add line: the sentinel closing the rows vec must not render as
/// its own `·  ·` ghost between the two.
#[test]
fn the_websearch_page_renders_no_ghost_add_row() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::WebSearch;
    settings.websearch = crate::screens::websearch_rows(
        &std::collections::BTreeMap::from([
            (
                "Exa".to_owned(),
                rhema_config::WebSearchInstance {
                    provider: "exa".to_owned(),
                    api_key: None,
                    secret_ref: None,
                    base_url: None,
                },
            ),
            (
                "Tavily".to_owned(),
                rhema_config::WebSearchInstance {
                    provider: "tavily".to_owned(),
                    api_key: None,
                    secret_ref: None,
                    base_url: None,
                },
            ),
        ]),
        &["Exa".to_owned(), "Tavily".to_owned()],
    );

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("1. Exa · exa"),
        "the provider rows render\n{text}"
    );
    assert!(text.contains("2. Tavily · tavily"));
    assert_eq!(
        text.matches("Add a provider").count(),
        1,
        "one add line, the loop's ghost gone\n{text}"
    );
    assert!(
        !text.contains("·  ·"),
        "no sentinel line between the providers and the add row\n{text}"
    );
    // The add line is the only PageRow hit at the row after the
    // providers: no doubled click target.
    let add_hits = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, SettingsHit::PageRow(3)))
        .count();
    assert_eq!(add_hits, 1, "one click target on the add row\n{text}");
}

/// The Decision models page: one row per instance with its kind, its
/// model (the kind's default for a blank), its endpoint when it has
/// one, the default mark, and the add row once, closing the list.
#[test]
fn the_decision_page_renders_its_rows_and_one_add_row() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Decision;
    let mut section = rhema_config::DecisionSettings {
        instance: Some("Local Jev".into()),
        ..Default::default()
    };
    section.instances.insert(
        "Jev".into(),
        rhema_config::DecisionInstance {
            provider: "jev".into(),
            api_key: Some("k".into()),
            secret_ref: None,
            model: Some("jev-preview".into()),
            account_id: None,
            base_url: None,
        },
    );
    section.instances.insert(
        "Local Jev".into(),
        rhema_config::DecisionInstance {
            provider: "jev".into(),
            api_key: None,
            secret_ref: None,
            model: None,
            account_id: None,
            base_url: Some("http://localhost:30000".into()),
        },
    );
    settings.decision = crate::screens::decision_rows(Some(&section), None);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("Decision models"),
        "the sidebar and the title: {text}"
    );
    assert!(
        text.contains("Jev · jev · jev-preview"),
        "the instance's own model: {text}"
    );
    assert!(
        // The kind reads as stored, the file's spelling.
        page_text(&text)
            .contains("Local Jev · jev · jev-latest · http://localhost:30000 no key · default"),
        "the default, the blank model's default, the endpoint, the missing key: {text}"
    );
    assert_eq!(
        text.matches("Add a decision model").count(),
        1,
        "one add row: {text}"
    );
    assert!(
        text.contains("enter toggles decision models"),
        "the footer hints follow the switch row: {text}"
    );
    settings.row = 1;
    hits.clear();
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("enter sets the default · d removes"),
        "the footer hints follow the selected model: {text}"
    );
    // The switch, two instance rows, and the add row register their
    // click targets.
    let page_rows = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, SettingsHit::PageRow(_)))
        .count();
    assert_eq!(page_rows, 4, "{hits:?}");
}

/// The empty page names the fact; the add row below it is the way
/// in, stated by the row itself, not by a second hint line.
#[test]
fn the_decision_page_without_instances_states_the_fact() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Decision;
    settings.decision = crate::screens::decision_rows(None, None);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..20)
        .map(|y| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(
        text.contains("no decision models in this profile"),
        "{text}"
    );
    assert!(!text.contains("TYPESAFE"), "{text}");
}

/// The removal confirm over the Decision models page names the
/// instance and its answer.
#[test]
fn the_decision_confirm_names_the_instance_and_its_answer() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Decision;
    settings.decision_confirm = Some("Jev".to_owned());
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 40)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let text: String = (0..40)
        .map(|y| {
            (0..80)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(text.contains(" Confirmation "), "{text}");
    assert!(
        text.contains("Are you sure you want to delete provider Jev?"),
        "{text}"
    );
    assert!(text.contains("y/n"), "{text}");
}

/// The add dialog: the four kinds on the kind stage, the input line
/// on the others, a key masked to its length, the hint or the error on
/// the status line.
#[test]
fn the_add_decision_dialog_renders_its_kinds_its_stages_and_the_masked_key() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.section = SettingsSection::Decision;
    settings.decision_dialog = Some(crate::screens::AddDecisionDialog::new(BTreeSet::new()));
    let draw = |settings: &crate::screens::SettingsScreen| {
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let text = draw(&settings);
    assert!(text.contains("Add a decision model"), "{text}");
    for display in ["Jev", "Clef", "OpenRouter", "Custom Jev endpoint"] {
        assert!(text.contains(display), "{display} on the kind list: {text}");
    }
    assert!(text.contains("❯ Jev"), "the first row highlighted: {text}");
    let press = |settings: &mut crate::screens::SettingsScreen, code: KeyCode| {
        settings
            .decision_dialog
            .as_mut()
            .unwrap()
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    };
    // Down to Clef, enter: the name line carries the suggestion and
    // its label; enter again reaches the account line.
    press(&mut settings, KeyCode::Down);
    press(&mut settings, KeyCode::Enter);
    let text = draw(&settings);
    assert!(text.contains("name: Clef"), "{text}");
    assert!(text.contains("name this instance"), "{text}");
    press(&mut settings, KeyCode::Enter);
    let text = draw(&settings);
    assert!(text.contains("account id: "), "{text}");
    assert!(text.contains("Cloudflare account id"), "{text}");
    // A blank enter leaves the error on the status line, in the warn
    // color.
    press(&mut settings, KeyCode::Enter);
    let text = draw(&settings);
    assert!(text.contains("An account id is required"), "{text}");
    // To the key line: the text shows its length, never its bytes.
    for c in "acct".chars() {
        press(&mut settings, KeyCode::Char(c));
    }
    press(&mut settings, KeyCode::Enter);
    for c in "sk-secret-1".chars() {
        press(&mut settings, KeyCode::Char(c));
    }
    let text = draw(&settings);
    assert!(text.contains("api key: "), "{text}");
    assert!(text.contains("(11 chars)"), "{text}");
    assert!(
        !text.contains("sk-secret-1"),
        "the key never renders: {text}"
    );
}

/// A page with no providers says so above its add row, on both pages
/// built from the web search template: the rows always carry the add
/// row, so "empty" is no instance above it.
#[test]
fn the_websearch_and_decision_pages_say_so_when_empty() {
    let draw = |section: SettingsSection| {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.section = section;
        settings.websearch = crate::screens::websearch_rows(&BTreeMap::new(), &[]);
        settings.decision = crate::screens::decision_rows(None, None);
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..16)
            .map(|y| {
                (0..100)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let web = draw(SettingsSection::WebSearch);
    assert!(web.contains("no providers in this profile"), "{web}");
    assert!(web.contains("+ Add a provider..."), "{web}");
    let decision = draw(SettingsSection::Decision);
    assert!(
        decision.contains("no decision models in this profile"),
        "{decision}"
    );
    assert!(decision.contains("+ Add a decision model..."), "{decision}");
}

/// The picker adapts to the width it is given: a narrow pane keeps the
/// names and drops the price, capabilities, and context tail, which is
/// what a host embedding it in a sidebar relies on.
#[test]
fn the_picker_drops_the_details_when_the_pane_is_narrow() {
    let mut card = model("model-a");
    card.input_token_limit = Some(200_000);
    card.pricing = Some(rhema_provider::Pricing {
        input_per_mtok: 1.25,
        output_per_mtok: 10.0,
        cached_input_per_mtok: None,
    });
    let picker = PickerScreen::new(vec![CatalogModel {
        provider: "google",
        instance: None,
        model: card,
    }]);
    let rows = |width: u16| {
        let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
        terminal
            .draw(|frame| render_picker(frame, &picker, &crate::icons::UNICODE, &DARK))
            .unwrap();
        (0..8)
            .map(|y| {
                (0..width)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    let wide = rows(80).join("\n");
    // The numbers sit in titled columns, not in a run-on tail.
    assert!(wide.contains("Model"), "{wide}");
    assert!(wide.contains("google/model-a  $1.25"), "{wide}");
    assert!(wide.contains("Out"), "{wide}");
    let narrow = rows(30).join("\n");
    assert!(narrow.contains("google/model-a"), "{narrow}");
    assert!(!narrow.contains("Out"), "the widest column goes: {narrow}");
    let tiny = rows(20).join("\n");
    assert!(tiny.contains("google/model-a"), "{tiny}");
    assert!(!tiny.contains('$'), "the numbers go last: {tiny}");
}

/// The component draws into whatever rect a host hands it, down to a
/// single row; the footer only appears when the area can spare it.
#[test]
fn the_picker_fills_a_short_inline_area() {
    let picker = ModelPicker::new(vec![CatalogModel {
        provider: "google",
        instance: None,
        model: model("model-a"),
    }]);
    let draw = |height: u16| {
        let area = Rect::new(2, 1, 30, height);
        let mut terminal = Terminal::new(TestBackend::new(36, 8)).unwrap();
        terminal
            .draw(|frame| {
                super::model_picker::render_model_picker(
                    frame,
                    area,
                    &picker,
                    &crate::icons::UNICODE,
                    &DARK,
                    &super::model_picker::PickerChrome {
                        title: Some("Models"),
                        hints: "",
                        focused: false,
                        prompt: "",
                    },
                );
            })
            .unwrap();
        (0..8)
            .map(|y| {
                (0..36)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    // Four rows: the title, the one model, and the status line.
    let tall = draw(4).join("\n");
    assert!(tall.contains("Models"), "{tall}");
    assert!(tall.contains("❯ google/model-a"), "{tall}");
    assert!(tall.contains("1 models"), "{tall}");
    // One row: the model alone, no title and no footer.
    let flat = draw(1).join("\n");
    assert!(flat.contains("google/model-a"), "{flat}");
    assert!(!flat.contains("Models"), "{flat}");
    assert!(!flat.contains("1 models"), "{flat}");
}

/// The pinned current model reads as the profile's own, not as a catalog
/// row: no price, no context, and an `in use` tag.
#[test]
fn the_current_row_reads_as_in_use() {
    let picker = ModelPicker::new(Vec::new()).with_current(Some(CurrentModel {
        provider: "google".into(),
        instance: None,
        id: "gemini-x".into(),
    }));
    let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
    terminal
        .draw(|frame| {
            super::model_picker::render_model_picker(
                frame,
                Rect::new(0, 0, 60, 6),
                &picker,
                &crate::icons::UNICODE,
                &DARK,
                &super::model_picker::PickerChrome {
                    title: None,
                    hints: "",
                    focused: true,
                    prompt: "",
                },
            );
        })
        .unwrap();
    let mut text = String::new();
    for y in 0..6 {
        for x in 0..60 {
            text.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
        text.push(' ');
    }
    assert!(text.contains("❯ google/gemini-x"), "{text}");
    assert!(text.contains("· in use"), "{text}");
}

/// A terminal too short for the whole page scrolls it to the selected
/// row instead of clipping it, and the rows the scroll pushed out of
/// the pane take no clicks.
#[test]
fn a_short_providers_page_scrolls_to_its_selected_row() {
    let mut settings = crate::screens::SettingsScreen::new();
    for name in ["a", "b"] {
        settings.stored.instances.insert(
            name.to_owned(),
            rhema_config::ProviderInstance {
                provider: "llama-cpp".into(),
                api_key: None,
                secret_ref: None,
                base_url: Some(format!("http://{name}:8080")),
                api: None,
                upstream: None,
            },
        );
    }
    settings.stored.instance = Some("a".into());
    // The add row is the last one; selecting it scrolls the pane.
    settings.row = 2;

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let mut screen = String::new();
    for y in 0..16 {
        for x in 0..60 {
            screen.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(screen.contains("+ Add a new instance..."), "{screen}");
    let page_rows = hits
        .iter()
        .filter(|(_, hit)| matches!(hit, crate::app::SettingsHit::PageRow(_)))
        .count();
    assert_eq!(page_rows, 3, "two instances plus the add row: {screen}");
}

/// The Models page while the catalog is out says so: a spinner on the
/// list's text column, no search box to type into, and the one key a
/// keyless page answers to.
#[test]
fn the_models_page_spins_while_the_catalog_loads() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    settings.model_picker.start_loading();
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let mut screen = String::new();
    for y in 0..14 {
        for x in 0..60 {
            screen.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(screen.contains("loading models…"), "{screen}");
    let spinner = screen
        .chars()
        .find(|c| "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".contains(*c))
        .expect("the loading line leads with a spinner");
    assert_eq!(
        spinner,
        crate::ui::status::spinner_char(settings.model_picker.loading_for()),
        "the frame steps off the picker's clock"
    );
    assert!(
        !screen.contains("filter:"),
        "no search box before a catalog: {screen}"
    );
    assert_eq!(
        settings.enter_action(),
        crate::screens::SettingsAction::ChooseModel,
        "the page still routes Enter, its picker has nothing to give"
    );
    assert!(
        screen.contains("esc back"),
        "the one key that answers: {screen}"
    );
}

/// While a batch is still out over rows that landed, the page draws
/// those rows, spins where the filter box will be, names the provider
/// that died, and offers the keys that still answer.
#[test]
fn the_models_page_draws_the_rows_that_landed_while_more_are_out() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    settings.model_picker.set_models(vec![CatalogModel {
        provider: "google",
        instance: None,
        model: model("model-a"),
    }]);
    settings.stored.provider = Some("google".into());
    settings.stored.model = Some("model-a".into());
    settings.sync_current_model();
    settings.model_picker.start_loading();
    settings.model_picker.failed = vec!["llama-cpp"];
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let mut screen = String::new();
    for y in 0..14 {
        for x in 0..80 {
            screen.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(
        screen.contains("google/model-a"),
        "the landed row: {screen}"
    );
    assert!(screen.contains("loading…"), "the spinner: {screen}");
    assert!(
        screen.contains("no models from llama-cpp"),
        "the dead provider: {screen}"
    );
    assert!(!screen.contains("filter:"), "no filter box yet: {screen}");
    assert!(
        screen.contains("enter choose · ctrl-a all · esc back"),
        "the keys that answer: {screen}"
    );
    let rows: Vec<usize> = hits
        .iter()
        .filter_map(|(_, hit)| match hit {
            crate::app::SettingsHit::PageRow(index) => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(rows, [0], "the landed row is clickable");
}

/// The Models page is the catalog as a page: one cursor, the page's,
/// walking the list, a filter line always drawn, the model in use
/// marked, and every drawn row clickable.
#[test]
fn the_models_page_lists_the_catalog_under_the_page_cursor() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    settings.model_picker.set_models(vec![
        CatalogModel {
            provider: "google",
            instance: None,
            model: model("model-a"),
        },
        CatalogModel {
            provider: "google",
            instance: None,
            model: model("model-b"),
        },
    ]);
    settings.stored.provider = Some("google".into());
    settings.stored.model = Some("model-a".into());
    settings.sync_current_model();
    assert_eq!(
        settings.model_picker.selected, 0,
        "the cursor opens on the model in use"
    );
    settings.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
    assert_eq!(
        settings.model_picker.selected, 1,
        "the page cursor moves it"
    );
    assert_eq!(
        settings.enter_action(),
        crate::screens::SettingsAction::ChooseModel
    );

    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(66, 14)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let mut screen = String::new();
    for y in 0..14 {
        for x in 0..60 {
            screen.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(screen.contains("Models"), "{screen}");
    assert!(screen.contains("google/model-a"), "{screen}");
    assert!(
        screen.contains("❯ google/model-b"),
        "the page cursor: {screen}"
    );
    assert!(screen.contains("· in use"), "the model that runs: {screen}");
    assert!(screen.contains("filter:"), "the search box: {screen}");
    assert!(
        screen.contains("enter choose"),
        "the page's hints: {screen}"
    );
    // The page's cursor sits in the page's own text column, under the
    // title, where every other page's row marker sits; the id follows a
    // cell later.
    // The page's cursor sits in the page's own text column, under the
    // title, where every other page's row marker sits; the id follows a
    // cell later.
    let row_cells = |y: u16| -> Vec<String> {
        (0..66)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_owned())
            .collect()
    };
    // Cells are one symbol each: a byte offset would miss on the
    // multi-byte glyphs the sidebar draws.
    let column_of = |y: u16, needle: &str| -> Option<usize> {
        let cells = row_cells(y);
        (0..cells.len()).find(|start| cells[*start..].concat().starts_with(needle))
    };
    let selected_row = (0..14)
        .find(|y| row_cells(*y).concat().contains("google/model-b"))
        .expect("the selected row is drawn");
    let id_x = column_of(selected_row, "google/model-b").expect("the id is drawn");
    assert_eq!(
        row_cells(selected_row)[id_x - 2],
        "❯",
        "the marker sits before the id: {screen}"
    );
    let heading = (0..14)
        .find(|y| row_cells(*y).concat().contains('⚙'))
        .expect("the heading row");
    assert_eq!(
        column_of(heading, "Models"),
        Some(id_x - 4),
        "the list sits two cells in under the title: {screen}"
    );
    let rows: Vec<usize> = hits
        .iter()
        .filter_map(|(_, hit)| match hit {
            crate::app::SettingsHit::PageRow(index) => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(rows, [0, 1], "each drawn row is clickable");
}

/// The catalog is a table: every column is titled, each title sits over
/// its own cells (`Model` over the names it titles), and the in-use
/// row's mark rides inside the model column so the numbers below it
/// still line up.
#[test]
fn the_models_page_lays_the_catalog_out_in_titled_columns() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    let card = |id: &str, in_price: f64, out_price: f64, vision: bool, ctx: u64| {
        let mut model = model(id);
        model.pricing = Some(rhema_provider::Pricing {
            input_per_mtok: in_price,
            cached_input_per_mtok: None,
            output_per_mtok: out_price,
        });
        model.supports_vision = Some(vision);
        model.input_token_limit = Some(ctx);
        model
    };
    settings.model_picker.set_models(vec![
        crate::screens::CatalogModel {
            provider: "mistral-vibe",
            instance: None,
            model: card("mistral-large-4-0", 0.70, 2.10, true, 1_048_576),
        },
        crate::screens::CatalogModel {
            provider: "opencode",
            instance: None,
            model: card("glm-5.3", 1.40, 4.40, true, 1_048_576),
        },
    ]);
    settings.stored.provider = Some("mistral-vibe".into());
    settings.stored.model = Some("mistral-large-4-0".into());
    settings.sync_current_model();
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(120, 26)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let row = |y: u16| -> Vec<String> {
        (0..120)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_owned())
            .collect()
    };
    let column_of = |y: u16, needle: &str| -> Option<usize> {
        let cells = row(y);
        (0..cells.len()).find(|start| cells[*start..].concat().starts_with(needle))
    };
    let header = (0..26)
        .find(|y| row(*y).concat().contains("Ctx"))
        .expect("the header row");
    let in_use_row = (0..26)
        .find(|y| row(*y).concat().contains("mistral-vibe/mistral-large-4-0"))
        .expect("the in-use row");
    let other = (0..26)
        .find(|y| row(*y).concat().contains("opencode/glm-5.3"))
        .expect("the other row");
    for (title, cells) in [
        ("In", ["$0.70", "$1.40"]),
        ("Out", ["$2.10", "$4.40"]),
        ("Cap.", ["◉", "◉"]),
        ("Ctx", ["1.0M", "1.0M"]),
    ] {
        let title_x = column_of(header, title).unwrap_or_else(|| panic!("{title} is titled"));
        for (y, cell) in [(in_use_row, cells[0]), (other, cells[1])] {
            assert_eq!(
                column_of(y, cell),
                Some(title_x),
                "{title} sits over its cells"
            );
        }
    }
    // `Model` names the names, so it starts over them.
    assert_eq!(
        column_of(header, "Model"),
        column_of(in_use_row, "mistral-vibe"),
        "the model column's title"
    );
    // The mark rides in the model column, never in a number's.
    assert!(
        row(in_use_row)
            .concat()
            .contains("mistral-large-4-0  · in use"),
        "the in-use mark: {}",
        row(in_use_row).concat()
    );
}

/// A narrow pane drops columns before it squeezes the names: an id
/// differentiates models at its tail, so it keeps the room.
#[test]
fn a_narrow_pane_drops_the_columns_before_the_names() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    let mut card = model("zai-glm-5-3-flash-vibe-free");
    card.input_token_limit = Some(262_144);
    card.pricing = Some(rhema_provider::Pricing {
        input_per_mtok: 0.15,
        cached_input_per_mtok: None,
        output_per_mtok: 0.50,
    });
    settings
        .model_picker
        .set_models(vec![crate::screens::CatalogModel {
            provider: "mistral-vibe",
            instance: None,
            model: card,
        }]);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(64, 18)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let mut text = String::new();
    for y in 0..18 {
        for x in 0..64 {
            text.push_str(terminal.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(text.contains("Model"), "the names keep their title: {text}");
    assert!(
        !text.contains("$") && !text.contains("Ctx"),
        "the numbers go: {text}"
    );
}

/// The page keeps its air: two rows under the border for a tall
/// terminal, three cells inside the sidebar, and the hints a row above
/// the bottom border — with every section still on a short one.
#[test]
fn the_settings_page_keeps_its_air() {
    let draw = |height: u16| -> Vec<String> {
        let settings = crate::screens::SettingsScreen::new();
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(90, height)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        (0..height)
            .map(|y| {
                (0..90)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    };
    let tall = draw(30);
    let title = tall
        .iter()
        .position(|row| row.contains('⚙'))
        .expect("the heading row");
    assert_eq!(title, 3, "two rows of air under the border");
    let inside = |row: &String| {
        // The border's own cells are not the page's.
        row.chars()
            .skip(1)
            .take(88)
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let last = (1..29)
        .rev()
        .find(|y| !inside(&tall[*y as usize]).is_empty())
        .expect("the page draws something");
    assert_eq!(last, 30 - 3, "the hints sit a row above the border");
    // A short terminal gives the top row back: the heading sits one row
    // under the border, and the grouped list scrolls under it.
    let short = draw(18);
    assert_eq!(
        short.iter().position(|row| row.contains('⚙')),
        Some(2),
        "one row of air on a short page"
    );
}

/// The titles read as titles: bold, a tone above the cells they name,
/// with a row of air under them.
#[test]
fn the_catalog_titles_are_typeset_apart_from_their_cells() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::Models);
    let mut card = model("glm-5.3");
    card.input_token_limit = Some(1_048_576);
    card.supports_vision = Some(true);
    card.pricing = Some(rhema_provider::Pricing {
        input_per_mtok: 1.40,
        cached_input_per_mtok: None,
        output_per_mtok: 4.40,
    });
    settings
        .model_picker
        .set_models(vec![crate::screens::CatalogModel {
            provider: "opencode",
            instance: None,
            model: card,
        }]);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(110, 26)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let row = |y: usize| -> Vec<(String, ratatui::style::Style)> {
        (0..110)
            .map(|x| {
                let cell = &terminal.backend().buffer()[(x as u16, y as u16)];
                (cell.symbol().to_owned(), cell.style())
            })
            .collect()
    };
    let text = |y: usize| row(y).iter().map(|(s, _)| s.clone()).collect::<String>();
    let header = (0..26)
        .find(|y| text(*y).contains("Cap."))
        .expect("the header");
    let line = (0..26)
        .find(|y| text(*y).contains("opencode/glm-5.3"))
        .expect("the row");
    assert!(line > header, "titles come first");
    assert_eq!(line, header + 2, "a row of air under the titles");
    // Past the sidebar: its labels are the screen's, not the table's.
    for x in 24..110 {
        let (symbol, style) = &row(header)[x];
        if symbol.trim().is_empty() || "│╭╮╰╯─".contains(symbol.as_str()) {
            continue;
        }
        assert!(
            style.add_modifier.contains(Modifier::BOLD),
            "the title cells are bold: {symbol:?}"
        );
    }
    // The cells are not bold: the title has to stand apart from them.
    let price = (0..110)
        .find(|x| row(line)[*x].0 == "$")
        .expect("the price cell");
    assert!(!row(line)[price].1.add_modifier.contains(Modifier::BOLD));
    assert_ne!(
        row(line)[price].1.fg,
        row(header)[price].1.fg,
        "the title sits a tone apart from the cell under it"
    );
}

/// The page hands the picker its whole body: a catalog that shrank the
/// block as rows were filtered away would walk the filter box up out
/// from under the hands typing in it.
#[test]
fn the_models_page_keeps_its_filter_box_where_it_stands() {
    let draw = |count: usize| -> (usize, usize, usize) {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.focus_section(SettingsSection::Models);
        let cards = (0..count)
            .map(|n| {
                let mut card = model(&format!("model-{n}"));
                card.input_token_limit = Some(1_048_576);
                card.pricing = Some(rhema_provider::Pricing {
                    input_per_mtok: 0.70,
                    cached_input_per_mtok: None,
                    output_per_mtok: 2.10,
                });
                crate::screens::CatalogModel {
                    provider: "mistral-vibe",
                    instance: None,
                    model: card,
                }
            })
            .collect();
        settings.model_picker.set_models(cards);
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 26)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        let text = |y: usize| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x as u16, y as u16)].symbol())
                .collect::<String>()
        };
        let header = (0..26)
            .find(|y| text(*y).contains("Model"))
            .expect("the header");
        let filter = (0..26)
            .find(|y| text(*y).contains("filter:"))
            .expect("the filter line");
        (header, header + 2, filter)
    };
    let (header, first, filter) = draw(3);
    assert_eq!(first, header + 2, "one row of air under the titles");
    let (small_header, _, small_filter) = draw(1);
    let (many_header, _, many_filter) = draw(12);
    assert_eq!(small_header, header);
    assert_eq!(many_header, header);
    assert_eq!(
        small_filter, many_filter,
        "the filter box holds its row whatever the catalog holds"
    );
    assert!(filter > first, "the rows sit above the filter");
}

/// A filter that matches nothing keeps its titles and says so in the
/// column the rows would have filled: the table does not collapse into
/// a bare "no match", and the columns it names are the catalog's, not
/// whatever the filter left.
#[test]
fn a_filter_with_no_match_keeps_the_titles_over_its_message() {
    let draw = |filter: &str| -> (Vec<(usize, String)>, usize, String) {
        let mut settings = crate::screens::SettingsScreen::new();
        settings.focus_section(SettingsSection::Models);
        let cards = ["aaaa-long-model-id", "b", "c-vision"]
            .into_iter()
            .map(|id| {
                let mut card = model(id);
                card.supports_vision = (id == "c-vision").then_some(true);
                card.input_token_limit = Some(1_048_576);
                card.pricing = Some(rhema_provider::Pricing {
                    input_per_mtok: 0.70,
                    cached_input_per_mtok: None,
                    output_per_mtok: 2.10,
                });
                crate::screens::CatalogModel {
                    provider: "mistral-vibe",
                    instance: None,
                    model: card,
                }
            })
            .collect();
        settings.model_picker.set_models(cards);
        settings.model_picker.filter = filter.to_owned();
        let mut hits = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 18)).unwrap();
        terminal
            .draw(|frame| {
                render_settings(
                    frame,
                    &settings,
                    &DARK,
                    &crate::icons::UNICODE,
                    &mut hits,
                    false,
                );
            })
            .unwrap();
        let text = |y: usize| {
            (0..100)
                .map(|x| terminal.backend().buffer()[(x as u16, y as u16)].symbol())
                .collect::<String>()
        };
        let header = (0..18)
            .find(|y| text(*y).contains("Cap."))
            .expect("the header");
        let row = text(header);
        let titles = ["Model", "In", "Out", "Cap.", "Ctx"]
            .into_iter()
            .map(|title| {
                let at = row.find(title).expect(title);
                // The header shares its line with the rule's box glyphs,
                // so a byte offset is not a column: count cells.
                (row[..at].chars().count(), title.to_owned())
            })
            .collect();
        (titles, header, text(header + 2))
    };
    let (full_titles, full_header, _) = draw("");
    let (titles, header, message) = draw("zzzz");
    assert_eq!(titles, full_titles, "the columns hold their places");
    assert_eq!(header, full_header, "the titles hold their row");
    assert!(message.contains("no match"), "{message}");
    // The page's column starts past the border and the sidebar; the
    // sidebar has section names of its own, "Models" among them, so
    // the title check reads the page alone.
    let page: String = message.chars().skip(21).collect();
    assert!(
        !page.contains("Model"),
        "the titles are a row of their own: {page}"
    );
    // Under the data, not under the marker column. The message shares
    // its line with the border and the sidebar headings, so both sides
    // are counted in cells, not bytes.
    let at = message.find("no match").expect("the message");
    let indent = message[..at].chars().count();
    assert_eq!(
        indent, full_titles[0].0,
        "the message starts where a row does: {titles:?}"
    );
}

/// A resume row is two lines: the prompt the pane can hold, then its
/// age and size. A summary wider than the pane is cut with an ellipsis
/// rather than clipped mid-word at the panel's border.
#[test]
fn the_resume_picker_draws_two_lines_a_session() {
    let now = 1_000_000_000_000u64;
    let screen = crate::screens::ResumeScreen::new(
        vec![
            crate::sessions::SavedSession {
                path: "first.json".into(),
                saved_at: now - 60_000,
                snippet: Some(
                    "a prompt that runs long enough to need the row's ellipsis, twice over"
                        .to_owned(),
                ),
                bytes: 66_403,
                workspace: "/home/u/projects/rhema".into(),
            },
            crate::sessions::SavedSession {
                path: "second.json".into(),
                saved_at: now - 7_200_000,
                snippet: None,
                bytes: 512,
                workspace: "/home/u/projects/rhema".into(),
            },
        ],
        now,
        false,
    );
    let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    terminal
        .draw(|frame| super::dialogs::render_resume_picker(frame, &screen, &DARK, None))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text: Vec<String> = (0..10)
        .map(|y| (0..40).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();

    assert!(
        text[1]
            .trim_matches(|ch: char| ch == '│' || ch.is_whitespace())
            .is_empty(),
        "a row of air under the frame: {text:#?}"
    );
    assert!(
        text[2].contains('❯'),
        "the marker rides the summary: {text:#?}"
    );
    assert!(
        text[2].contains('…'),
        "the summary is ellipsized to the pane: {text:#?}"
    );
    assert!(
        !text[2].contains("twice over"),
        "the tail does not fit: {text:#?}"
    );
    let inner = |y: usize| {
        text[y]
            .trim_matches(|ch: char| ch == '│' || ch.is_whitespace())
            .to_owned()
    };
    assert_eq!(inner(3), "1m ago · 65 KB", "{text:#?}");
    assert_eq!(
        text[2].chars().position(|ch| ch == 'a'),
        text[3].chars().position(|ch| ch == '1'),
        "the summary and its metadata share a left margin: {text:#?}"
    );
    assert!(text[4].contains("(no preview)"), "{text:#?}");
    assert_eq!(inner(5), "2h ago · 512 B", "{text:#?}");
}

/// Across every workspace, the metadata line names the workspace
/// before the age and size, trimmed the footer's way.
#[test]
fn the_all_workspaces_resume_picker_names_each_workspace() {
    let now = 1_000_000_000_000u64;
    let mut screen = crate::screens::ResumeScreen::new(
        vec![crate::sessions::SavedSession {
            path: "first.json".into(),
            saved_at: now - 60_000,
            snippet: Some("a prompt".to_owned()),
            bytes: 66_403,
            workspace: "/home/u/projects/rhema".into(),
        }],
        now,
        true,
    );
    let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
    terminal
        .draw(|frame| {
            super::dialogs::render_resume_picker(
                frame,
                &screen,
                &DARK,
                Some(std::path::Path::new("/home/u")),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text: Vec<String> = (0..8)
        .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    assert!(
        text[3].contains("projects/rhema · 1m ago · 65 KB"),
        "the workspace precedes the facts: {text:#?}"
    );
    assert!(
        text.iter().any(|row| row.contains("ctrl-a this workspace")),
        "the footer names the way back: {text:#?}"
    );

    // The workspace gives way first when the pane is narrow.
    screen.show_all = true;
    let mut terminal = Terminal::new(TestBackend::new(28, 8)).unwrap();
    terminal
        .draw(|frame| {
            super::dialogs::render_resume_picker(
                frame,
                &screen,
                &DARK,
                Some(std::path::Path::new("/home/u")),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row: String = (0..28).map(|x| buffer[(x, 3)].symbol()).collect();
    assert!(row.contains('…'), "the workspace is the part cut: {row:?}");
    assert!(row.contains("1m ago"), "the age survives: {row:?}");
    assert!(row.contains("65 KB"), "the size survives: {row:?}");
}

/// The clamped tail breaks at a whitespace in the row's second half,
/// and the halves are counted in chars: comparing a byte offset with a
/// char count cut lines holding any multibyte character far too early.
#[test]
fn a_clamped_line_measures_its_halves_in_chars() {
    // `éé abc` is six characters but eight bytes: the space sits at byte
    // four, past half the bytes, and at char two, before half the chars.
    let rows = wrap_clamped("éé abcde f", 8, 0, 1, ratatui::style::Style::default());
    assert_eq!(rows.len(), 1);
    let text: String = rows[0]
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text, "éé abc…", "the words that fit are kept");
}

/// The page header is one line: the title, a rule, and the section's
/// state at the rule's tail. A state too long for the pane is dropped
/// rather than clipped, and the title never gives way.
#[test]
fn the_page_header_carries_the_section_and_its_state() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.profile = "personal".into();
    settings.stored.provider = Some("google".into());
    settings.stored.model = Some("gemini-3".into());
    fn text(settings: &crate::screens::SettingsScreen, width: usize) -> String {
        crate::ui::settings::settings_page(settings, &DARK, width, None)
            .0
            .first()
            .map(|line| line.to_string())
            .unwrap_or_default()
    }
    let providers = text(&settings, 100);
    assert!(providers.starts_with("Providers "), "{providers}");
    assert!(!providers.contains("personal"), "{providers}");
    assert!(!providers.contains("google/gemini-3"), "{providers}");

    settings.focus_section(SettingsSection::Profiles);
    let wide = text(&settings, 100);
    assert!(wide.starts_with("Profiles "), "{wide}");
    assert!(wide.ends_with(" personal"), "{wide}");
    assert!(wide.contains('─'), "a rule fills the middle: {wide}");
    assert_eq!(
        unicode_width::UnicodeWidthStr::width(wide.as_str()),
        100,
        "the header fills the pane exactly"
    );
    // A narrow pane keeps the title and the rule, and drops the state.
    let narrow = text(&settings, 15);
    assert!(narrow.starts_with("Profiles "), "{narrow}");
    assert!(!narrow.contains("personal"), "{narrow}");
    assert_eq!(unicode_width::UnicodeWidthStr::width(narrow.as_str()), 15);
}

/// The page's text column stops at 100 cells on a wide terminal: the
/// click targets and the picker agree with the text they sit on.
#[test]
fn the_page_caps_its_text_column() {
    let mut settings = crate::screens::SettingsScreen::new();
    settings.focus_section(SettingsSection::About);
    let mut hits = Vec::new();
    let mut terminal = Terminal::new(TestBackend::new(200, 30)).unwrap();
    terminal
        .draw(|frame| {
            render_settings(
                frame,
                &settings,
                &DARK,
                &crate::icons::UNICODE,
                &mut hits,
                false,
            );
        })
        .unwrap();
    let rows: Vec<String> = (0..30)
        .map(|y| {
            (0..200)
                .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                .collect()
        })
        .collect();
    let header = rows
        .iter()
        .find(|row| row.contains("About ─"))
        .expect("the header");
    // Past the cap, the header's rule has ended: the row is blank
    // from there to the border, which still runs to the far edge.
    let start = header[..header.find("About ─").expect("the title")]
        .chars()
        .count();
    let column: String = header.chars().skip(start).take(100).collect();
    assert!(
        column.ends_with(&format!("v{}", env!("CARGO_PKG_VERSION"))),
        "the state closes the capped column: {column}"
    );
    assert!(
        header
            .chars()
            .skip(start + 100)
            .take(10)
            .all(|ch| ch == ' '),
        "nothing draws past the cap: {header}"
    );
    assert!(
        header.trim_end().ends_with('│'),
        "the border keeps its edge"
    );
}
