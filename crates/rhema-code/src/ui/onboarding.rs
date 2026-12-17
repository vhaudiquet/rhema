//! The first-run wizard: the logo rail, the connected step, and the body
//! each action renders.

use super::*;

/// The logo's height in cell rows; the width doubles it because cells
/// are roughly twice as tall as wide, the image stays square.
const ONBOARDING_LOGO_ROWS: u16 = 10;

/// The wizard's rail width: wide enough for the logo and the step
/// labels, narrow enough to leave the body its room.
const ONBOARDING_RAIL: u16 = 26;

/// The onboarding wizard: the logo rail on the left (the terminal
/// graphics image on kitty and Ghostty, the wordmark elsewhere), the
/// step's body on the right, one footer of hints. The same chrome the
/// settings screen wears.
pub(crate) fn render_onboarding(
    frame: &mut Frame,
    wizard: &crate::onboarding::OnboardingScreen,
    icons: &crate::icons::Icons,
    theme: &Theme,
    logo_rect: &mut Option<Rect>,
    hits: &mut Vec<(Rect, crate::app::OnboardingHit)>,
) {
    let area = frame.area();
    let block = super::chrome::panel(Some(" Welcome to rhema "), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [rail_area, page_area] =
        Layout::horizontal([Constraint::Length(ONBOARDING_RAIL), Constraint::Min(24)]).areas(inner);
    let [content_area, footer_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(page_area);
    let text_width = content_area.width.saturating_sub(4) as usize;

    // The rail: the logo, the wordmark, a rule, then the steps. The
    // passed ones carry a check, the current one is highlighted, and
    // the ones ahead stay dim.
    let mut rail = Vec::new();
    if crate::term_image::supported() {
        // The image composites over these reserved rows after the
        // frame; the rect is what the runner places against.
        *logo_rect = Some(Rect {
            x: rail_area.x + 1,
            y: rail_area.y + 1,
            width: ONBOARDING_LOGO_ROWS * 2,
            height: ONBOARDING_LOGO_ROWS,
        });
        for _ in 0..ONBOARDING_LOGO_ROWS {
            rail.push(Line::default());
        }
    } else {
        // The wordmark fallback: the banner's mark, larger in spirit if
        // not in cells.
        rail.push(Line::from(vec![
            Span::raw("ῥ").fg(theme.accent_text).bold(),
        ]));
        rail.push(Line::default());
    }
    rail.push(Line::from(Span::raw("Rhema Code").bold()));
    rail.push(Line::from(Span::raw(crate::VERSION_LABEL).fg(theme.text3)));
    rail.push(Line::default());
    rail.push(Line::from(super::chrome::rule(
        rail_area.width.saturating_sub(2) as usize,
        theme,
    )));
    // The steps read as a progress list, not a menu: a check for the
    // ones passed, a filled dot for the current one, a hollow dot for
    // the ones ahead. The rows stay clickable, but the glyphs say where
    // the wizard is rather than where a cursor might move.
    let steps = crate::onboarding::OnboardingStep::ALL;
    let current = steps
        .iter()
        .position(|step| *step == wizard.step)
        .unwrap_or(0);
    rail.push(Line::from(
        Span::raw(format!("Step {} of {}", current + 1, steps.len())).fg(theme.text3),
    ));
    rail.push(Line::default());
    let rail_width = rail_area.width.saturating_sub(2) as usize;
    for (index, step) in steps.iter().enumerate() {
        // The rail line this row will render at: the hit rect's y
        // counts the top padding in, the way the settings sidebar's
        // rects do.
        let rail_line = rail.len();
        let is_current = index == current;
        let is_done = index < current;
        let (glyph, glyph_style) = match (is_done, is_current) {
            (_, true) => ("● ", Style::default().fg(theme.accent_text)),
            (true, false) => ("✓ ", Style::default().fg(theme.ok)),
            (false, false) => ("○ ", Style::default().fg(theme.text3)),
        };
        let label_style = if is_current {
            Style::default().fg(theme.accent_text).bold()
        } else if is_done {
            Style::default().fg(theme.text2)
        } else {
            Style::default().fg(theme.text3)
        };
        let label = step.label().to_owned();
        let used = 2 + label.chars().count();
        let filler = rail_width.saturating_sub(used);
        let mut line = Line::from(vec![
            Span::styled(glyph, glyph_style),
            Span::styled(label, label_style),
            Span::raw(" ".repeat(filler)),
        ]);
        if is_current {
            line = line.style(Style::default().bg(theme.elevated));
        }
        rail.push(line);
        hits.push((
            Rect {
                x: rail_area.x + 1,
                y: rail_area.y + 1 + rail_line as u16,
                width: rail_area.width.saturating_sub(2),
                height: 1,
            },
            crate::app::OnboardingHit::RailStep(*step),
        ));
    }
    frame.render_widget(
        Paragraph::new(rail).block(Block::default().padding(Padding::new(1, 1, 1, 0))),
        rail_area,
    );

    let (body, footer) = onboarding_body(wizard, theme, text_width);
    // The model step's rows are the shared picker, drawn under the
    // step's heading rather than wrapped into its paragraph: it owns
    // its scrolling and its highlight.
    let picker_rows = if wizard.step == crate::onboarding::OnboardingStep::Model {
        u16::try_from(body.len()).unwrap_or(u16::MAX)
    } else {
        content_area.height
    };
    let [body_area, picker_area] =
        Layout::vertical([Constraint::Length(picker_rows), Constraint::Min(0)]).areas(content_area);
    frame.render_widget(
        Paragraph::new(body).block(Block::default().padding(Padding::new(2, 2, 1, 0))),
        body_area,
    );
    if wizard.step == crate::onboarding::OnboardingStep::Model {
        // Inset to the step body's own margin: two cells, the same the
        // body's text keeps from the panel.
        let picker_area = Rect {
            x: picker_area.x + 2,
            y: picker_area.y + 1,
            width: picker_area.width.saturating_sub(4),
            height: picker_area.height.saturating_sub(1),
        };
        super::model_picker::render_model_picker(
            frame,
            picker_area,
            &wizard.picker,
            icons,
            theme,
            &super::model_picker::PickerChrome {
                title: None,
                hints: "",
                focused: true,
                prompt: "",
            },
        );
    }
    frame.render_widget(
        Paragraph::new(Line::from(footer)).block(Block::default().padding(Padding::horizontal(2))),
        footer_area,
    );
}

/// The stored profile's provider as a label, the active instance's
/// name in parens after it. Both the "currently configured" block and
/// the finish summary name the provider this way.
fn stored_provider(stored: &rhema_config::Profile) -> Option<String> {
    stored.provider_name().map(|name| match &stored.instance {
        Some(instance) => format!("{name} ({instance})"),
        None => name,
    })
}

/// The "currently configured" block the wizard shows on the Welcome
/// and Login steps when a config already exists, a `rhema onboard`
/// rerun must show what is connected, not start from a blank slate.
pub(crate) fn connected_lines(
    stored: &rhema_config::Profile,
    profile_name: &str,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let provider = stored_provider(stored);
    if provider.is_none() && stored.model.is_none() {
        return lines;
    }
    lines.push(Line::from(Span::raw("Currently configured").bold()));
    lines.push(Line::from(super::chrome::rule(width, theme)));
    let value = |text: String| Span::raw(text).fg(theme.text);
    if let Some(provider) = provider {
        lines.push(Line::from(vec![
            Span::raw("provider  ").fg(theme.text3),
            value(provider),
        ]));
    }
    if let Some(model) = &stored.model {
        lines.push(Line::from(vec![
            Span::raw("model     ").fg(theme.text3),
            value(model.clone()),
        ]));
    }
    lines.push(Line::from(vec![
        Span::raw("profile   ").fg(theme.text3),
        value(profile_name.to_owned()),
    ]));
    lines.push(Line::default());
    lines
}

/// The step's body lines and the footer hints. The dialog, while the
/// login step runs one, renders inline, the same stages the settings'
/// modal shows, in the wizard's own pane.
pub(crate) fn onboarding_body(
    wizard: &crate::onboarding::OnboardingScreen,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Span<'static>>) {
    use crate::onboarding::OnboardingStep as Step;
    let footer = |hints: &str| vec![Span::raw(hints.to_owned()).fg(theme.text3)];
    let title = |text: &str, lines: &mut Vec<Line<'static>>| {
        lines.push(Line::from(Span::raw(text.to_owned()).bold()));
        lines.push(Line::from(super::chrome::rule(width, theme)));
        lines.push(Line::default());
    };
    let mut lines = Vec::new();
    let hints = match wizard.step {
        Step::Welcome => {
            title("Rhema Code", &mut lines);
            lines.extend(connected_lines(
                &wizard.stored,
                &wizard.default_profile,
                theme,
                width,
            ));
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "This step by step assistant will help you configure \
                         Rhema Code.",
                    )
                    .fg(theme.text)
                    .bold(),
                ),
                width,
            ));
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw("Everything is revisitable later in /settings.").fg(theme.text2),
                ),
                width,
            ));
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(Span::raw("Rhema Code works better with:").fg(theme.text2)),
                width,
            ));
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "- modern terminals, like Ghostty, Kitty, Konsole, WezTerm, \
                         Rio, iTerm2, or any libghostty-based terminal (Rex, \
                         Herdr, Monstar...)",
                    )
                    .fg(theme.text2),
                ),
                width,
            ));
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "- nerd fonts, like Fira Code, JetBrains Mono, Hack, \
                         Cascadia Code, Meslo... (Nerd Font variant)",
                    )
                    .fg(theme.text2),
                ),
                width,
            ));
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "Please use Rhema Code in a modern terminal with a nerd \
                         font for the best experience.",
                    )
                    .fg(theme.text2),
                ),
                width,
            ));
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(Span::raw("Press Enter to continue.").fg(theme.text).bold()),
                width,
            ));
            footer("enter start · esc quit")
        }
        Step::Login => {
            if let Some(dialog) = &wizard.dialog {
                let heading = if dialog.stage == crate::screens::DialogStage::SelectProvider {
                    format!("Add a login · {}", dialog.selected_category().label())
                } else {
                    "Add a login".to_owned()
                };
                title(&heading, &mut lines);
                match dialog.stage {
                    crate::screens::DialogStage::SelectCategory => {
                        for (index, category) in ProviderCategory::ALL.iter().enumerate() {
                            let selected = index == dialog.selected_category;
                            let style = if selected {
                                Style::default().fg(theme.text).bold()
                            } else {
                                Style::default().fg(theme.text2)
                            };
                            lines.push(Line::from(vec![
                                super::chrome::marker(selected, theme),
                                Span::styled(category.label(), style),
                            ]));
                        }
                    }
                    crate::screens::DialogStage::SelectProvider => {
                        for (index, entry) in dialog.visible_providers().iter().enumerate() {
                            let selected = index == dialog.selected;
                            let style = if selected {
                                Style::default().fg(theme.text).bold()
                            } else {
                                Style::default().fg(theme.text2)
                            };
                            lines.push(Line::from(vec![
                                super::chrome::marker(selected, theme),
                                Span::styled(entry.name.to_owned(), style),
                            ]));
                        }
                    }
                    crate::screens::DialogStage::ChooseApi => {
                        for (index, (label, _)) in crate::screens::API_CHOICES.iter().enumerate() {
                            let selected = index == dialog.selected_api;
                            lines.push(Line::from(vec![
                                super::chrome::marker(selected, theme),
                                Span::styled(
                                    (*label).to_string(),
                                    if selected {
                                        ratatui::style::Style::default().fg(theme.text).bold()
                                    } else {
                                        ratatui::style::Style::default().fg(theme.text2)
                                    },
                                ),
                            ]));
                        }
                    }
                    crate::screens::DialogStage::NameInstance
                    | crate::screens::DialogStage::EnterCredential => {
                        lines.push(Line::from(vec![
                            Span::raw(dialog.input_label()).fg(theme.text3),
                            Span::raw(dialog.masked_input()).bold(),
                        ]));
                    }
                    crate::screens::DialogStage::Flow => {
                        lines.extend(dialog_flow_lines(dialog, theme, width).lines);
                    }
                }
                let status = match &dialog.status {
                    crate::screens::DialogStatus::Idle => {
                        Line::from(dialog.input_hint()).fg(theme.text3)
                    }
                    crate::screens::DialogStatus::Validating => {
                        Line::from("validating…").fg(theme.text3)
                    }
                    crate::screens::DialogStatus::Error(message) => {
                        Line::from(message.clone()).fg(theme.error)
                    }
                };
                lines.push(Line::default());
                lines.push(status);
                footer("esc back")
            } else {
                title("A provider to serve the turns", &mut lines);
                // The logins this profile already holds, a rerun
                // shows what is connected before offering another.
                // Owned copies: the rows must not borrow the snapshot
                // the loop reads.
                let entries: Vec<(String, String)> = wizard
                    .stored
                    .instance_entries()
                    .into_iter()
                    .map(|(name, instance)| (name.to_owned(), instance.provider.clone()))
                    .collect();
                let active = wizard
                    .stored
                    .active_instance()
                    .map(|(name, _)| name.to_owned());
                for (name, provider) in entries {
                    let dot = if Some(name.as_str()) == active.as_deref() {
                        theme.ok
                    } else {
                        theme.text3
                    };
                    lines.push(Line::from(vec![
                        Span::raw("● ").fg(dot),
                        Span::raw(name).fg(theme.text2),
                        Span::raw(format!(" ({provider})")).fg(theme.text3),
                    ]));
                }
                if !wizard.stored.instances.is_empty() {
                    lines.push(Line::default());
                }
                let rows = ["+ add a login", "skip for now"];
                for (index, row) in rows.iter().enumerate() {
                    let selected = index == wizard.row;
                    lines.push(Line::from(vec![
                        super::chrome::marker(selected, theme),
                        Span::raw((*row).to_owned()).fg(if selected {
                            theme.text
                        } else {
                            theme.text2
                        }),
                    ]));
                }
                lines.push(Line::default());
                let note = if wizard.backend_ready || !wizard.stored.instances.is_empty() {
                    "a provider is already configured, so adding another is optional"
                } else {
                    "the login validates by fetching the provider's model list"
                };
                lines.push(Line::from(Span::raw(note).fg(theme.text3)));
                footer("enter select · esc back")
            }
        }
        // The model rows are the shared picker drawn under this
        // heading; `render_onboarding` gives it the room below.
        Step::Model => {
            title("Pick a model", &mut lines);
            // Nothing to type into or pick while the catalog is out.
            footer(
                wizard
                    .picker
                    .state_hints("type to filter · enter choose · ctrl-a all · esc back"),
            )
        }
        Step::Profile => {
            if let Some(dialog) = &wizard.profile_dialog {
                title("A new profile", &mut lines);
                lines.push(Line::from(vec![
                    Span::raw("name: ").fg(theme.text3),
                    Span::raw(dialog.input.clone()).bold(),
                    Span::raw("▌").fg(theme.accent_text),
                ]));
                lines.push(Line::default());
                let status = match &dialog.error {
                    Some(error) => Line::from(error.clone()).fg(theme.error),
                    None => {
                        Line::from("name the profile · enter creates · esc cancels").fg(theme.text3)
                    }
                };
                lines.push(status);
                footer("enter create · esc cancel")
            } else {
                title("The default profile", &mut lines);
                for (index, (name, profile)) in wizard.profiles.iter().enumerate() {
                    let selected = index == wizard.row;
                    let is_default = name == &wizard.default_profile;
                    let mut detail = match &profile.provider {
                        Some(provider) => provider.clone(),
                        None => "no provider".to_owned(),
                    };
                    if let Some(model) = &profile.model {
                        detail.push_str(&format!(" · {model}"));
                    }
                    let line = Line::from(vec![
                        super::chrome::marker(selected, theme),
                        Span::raw(name.clone()).fg(if selected { theme.text } else { theme.text2 }),
                        Span::raw(if is_default { "  · default" } else { "" })
                            .fg(theme.accent_text),
                        Span::raw(format!("  {detail}")).fg(theme.text3),
                    ]);
                    lines.push(if selected {
                        line.style(Style::default().bg(theme.elevated))
                    } else {
                        line
                    });
                }
                let selected = wizard.row == wizard.profiles.len();
                lines.push(Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw("+ Add a new profile...").fg(if selected {
                        theme.text
                    } else {
                        theme.text2
                    }),
                ]));
                lines.push(Line::default());
                lines.push(Line::from(
                    Span::raw(
                        "profiles keep settings apart, so work and personal stay side by side",
                    )
                    .fg(theme.text3),
                ));
                footer("↑↓ select · enter continue · esc back")
            }
        }
        Step::Appearance => {
            title("Colors", &mut lines);
            for (index, palette) in crate::palette::Palette::ALL.iter().enumerate() {
                let selected = index == wizard.row;
                lines.push(Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(palette.label().to_owned()).fg(if selected {
                        theme.text
                    } else {
                        theme.text2
                    }),
                ]));
            }
            lines.push(Line::default());
            lines.push(Line::from(
                Span::raw("moving previews the palette live; enter keeps it").fg(theme.text3),
            ));
            footer("↑↓ preview · enter continue · esc back")
        }
        Step::Icons => {
            title("Icons", &mut lines);
            // Each row draws its own set's badges: the footer's glyphs
            // right where the choice is made, so the terminal's font
            // answers by rendering, the one honest test there is. A
            // flavor without the font behind it reads as boxes here.
            // The names share one column, the previews start together,
            // so the eye compares sets, not indents.
            let label = |flavor: &crate::icons::Flavor| match flavor {
                crate::icons::Flavor::Nerd => "Nerd Font",
                crate::icons::Flavor::Unicode => "Unicode",
            };
            let label_width = crate::icons::Flavor::ALL
                .iter()
                .map(|flavor| label(flavor).chars().count())
                .max()
                .unwrap_or(0);
            for (index, flavor) in crate::icons::Flavor::ALL.iter().enumerate() {
                let selected = index == wizard.row;
                let set = flavor.set();
                let preview = [
                    set.thinking,
                    (set.context)(0.5),
                    set.folder,
                    set.allowance,
                    set.settings,
                    set.subagent,
                    set.jobs,
                    set.vision,
                    set.sandbox,
                    set.read,
                    set.write,
                    set.edit,
                    set.remove,
                    set.transfer,
                    set.network,
                    set.run,
                    set.git,
                    set.search,
                    set.directory,
                    set.zoom,
                ]
                .join("  ");
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(format!("{:<width$}", label(flavor), width = label_width))
                        .fg(if selected { theme.text } else { theme.text2 }),
                    Span::raw(format!("  {preview}")).fg(theme.text3),
                ]);
                lines.push(if selected {
                    line.style(Style::default().bg(theme.elevated))
                } else {
                    line
                });
            }
            lines.push(Line::default());
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "If the nerd glyphs read as boxes, install and set a \
                         nerd font in your terminal",
                    )
                    .fg(theme.text2),
                ),
                width,
            ));
            lines.extend(wrap_line(
                &Line::from(
                    Span::raw(
                        "Where a nerd font is not possible, Unicode renders \
                         in any terminal",
                    )
                    .fg(theme.text2),
                ),
                width,
            ));
            footer("↑↓ preview · enter continue · esc back")
        }
        Step::Skills => {
            title("Bundled skills", &mut lines);
            if wizard.skills.is_empty() {
                lines.push(Line::from(
                    Span::raw("no skills discovered").fg(theme.text3),
                ));
            }
            for (index, skill) in wizard.skills.iter().enumerate() {
                let selected = index == wizard.row;
                let dot = if skill.enabled { "●" } else { "○" };
                let dot_color = if skill.enabled { theme.ok } else { theme.text3 };
                let line = Line::from(vec![
                    super::chrome::marker(selected, theme),
                    Span::raw(dot).fg(dot_color),
                    Span::raw(" ").fg(theme.text3),
                    Span::raw(skill.name.clone()).fg(if skill.enabled {
                        theme.text
                    } else {
                        theme.text3
                    }),
                    Span::raw(format!(" · {}", skill.source.label())).fg(theme.text3),
                ]);
                lines.push(if selected {
                    line.style(Style::default().bg(theme.elevated))
                } else {
                    line
                });
                // The description, at most two rows, the same cap the
                // settings Skills page applies.
                lines.extend(crate::ui::wrap_clamped(
                    &skill.description,
                    width,
                    4,
                    2,
                    Style::default().fg(theme.text3),
                ));
                // The license, a step dimmer than the description, the
                // same treatment the settings Skills page gives it.
                if let Some(license) = &skill.license {
                    lines.extend(crate::ui::wrap_clamped(
                        license,
                        width,
                        4,
                        1,
                        Style::default().fg(theme.text3).dim(),
                    ));
                }
            }
            footer("space/t toggle · enter continue · esc back")
        }
        Step::Finish => {
            title("Ready", &mut lines);
            // The wizard's own login first, then the config's stored
            // one: a rerun that skipped the login still has a provider
            // to name.
            let provider = wizard
                .chosen_provider
                .clone()
                .or_else(|| stored_provider(&wizard.stored))
                .unwrap_or_else(|| "none yet, /login later".to_owned());
            let model = wizard
                .chosen_model
                .clone()
                .or_else(|| wizard.stored.model.clone())
                .unwrap_or_else(|| "none yet, /model later".to_owned());
            lines.push(Line::from(vec![
                Span::raw("provider  ").fg(theme.text3),
                Span::raw(provider).fg(theme.text),
            ]));
            lines.push(Line::from(vec![
                Span::raw("model     ").fg(theme.text3),
                Span::raw(model).fg(theme.text),
            ]));
            lines.push(Line::from(vec![
                Span::raw("profile   ").fg(theme.text3),
                Span::raw(wizard.default_profile.clone()).fg(theme.text),
            ]));
            lines.push(Line::default());
            lines.push(Line::from(
                Span::raw("Everything lives in /settings; rhema onboard runs this wizard again.")
                    .fg(theme.text2),
            ));
            footer("enter finish")
        }
    };
    if let Some(error) = &wizard.error {
        lines.push(Line::default());
        lines.extend(wrap_line(
            &Line::from(Span::raw(error.clone())).fg(theme.error),
            width,
        ));
    }
    let hints: Vec<Span<'static>> = hints;
    let lines: Vec<Line<'static>> = lines;
    (lines, hints)
}
