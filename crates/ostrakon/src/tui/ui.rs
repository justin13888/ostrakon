//! Drawing.

use karet_fileview::image::Image;
use karet_fileview::image::ImageWidget;
use ratatui::Frame;
use ratatui::layout::Constraint;
use ratatui::layout::Layout;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::Clear;
use ratatui::widgets::Gauge;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Wrap;

use super::app::App;
use super::app::Dialog;
use super::app::Focus;
use super::app::TreeItem;
use crate::cli::kind_name;
use crate::cli::truncate;

const DIM: Style = Style::new().fg(Color::DarkGray);
const ACCENT: Color = Color::Cyan;

fn focus_block(title: String, focused: bool) -> Block<'static> {
    let b = Block::bordered().title(title);
    if focused {
        b.border_style(Style::new().fg(ACCENT))
    } else {
        b.border_style(DIM)
    }
}

fn short_ts(ts: &str) -> String {
    ts.get(..16)
        .map(|s| s.replace('T', " "))
        .unwrap_or_else(|| ts.to_owned())
}

/// Draw the whole UI. Returns the preview rect if an image was drawn there.
pub fn draw(f: &mut Frame<'_>, app: &App, preview: Option<&Image>) -> Option<Rect> {
    let [top, body, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(7),
    ])
    .areas(f.area());
    draw_top(f, app, top);
    let [left, mid, right] = Layout::horizontal([
        Constraint::Percentage(24),
        Constraint::Percentage(46),
        Constraint::Percentage(30),
    ])
    .areas(body);
    draw_tree(f, app, left);
    draw_messages(f, app, mid);
    let rect = draw_detail(f, app, right, preview);
    draw_bottom(f, app, bottom);
    if let Some(d) = &app.dialog {
        draw_dialog(f, app, d);
    }
    rect
}

fn draw_top(f: &mut Frame<'_>, app: &App, area: Rect) {
    let s = &app.stats;
    let me = app
        .me
        .map_or("not discovered".to_owned(), |m| m.to_string());
    let line = Line::from(vec![
        Span::styled(
            " ostrakon ",
            Style::new()
                .bg(ACCENT)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" {}  account {me}  ", app.ws.repo.root().display())),
        Span::styled(
            format!(
                "msgs {} (archived {})  unsealed {}  blobs {}  ",
                s.messages, s.messages_sealed, s.unsealed, s.blobs
            ),
            DIM,
        ),
        if s.gaps > 0 {
            Span::styled(format!("gaps {} ", s.gaps), Style::new().fg(Color::Yellow))
        } else {
            Span::raw("")
        },
        Span::styled("  ? help", DIM),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn draw_tree(f: &mut Frame<'_>, app: &App, area: Rect) {
    let items: Vec<ListItem<'_>> = app
        .tree
        .iter()
        .map(|t| match t {
            TreeItem::Header(h) => ListItem::new(Line::styled(
                truncate(h, 40),
                Style::new().add_modifier(Modifier::BOLD).fg(ACCENT),
            )),
            TreeItem::Channel(i, depth) => {
                let c = &app.channels[*i];
                let prefix = if *depth > 0 {
                    "  └ "
                } else if matches!(c.kind, 1 | 3) {
                    "  @ "
                } else {
                    "  # "
                };
                let active = app.current == Some(c.id);
                let mut spans = vec![Span::styled(
                    format!("{prefix}{}", truncate(&c.display, 22)),
                    if active {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                )];
                if c.messages > 0 {
                    spans.push(Span::styled(format!(" {}", c.messages), DIM));
                    if c.sealed > 0 {
                        spans.push(Span::styled(
                            format!(" ✓{}", c.sealed),
                            Style::new().fg(Color::Green),
                        ));
                    }
                    if c.marked_delete > 0 {
                        spans.push(Span::styled(
                            format!(" ✗{}", c.marked_delete),
                            Style::new().fg(Color::Red),
                        ));
                    }
                }
                if c.error.is_some() {
                    spans.push(Span::styled(" !", Style::new().fg(Color::Red)));
                }
                ListItem::new(Line::from(spans))
            },
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(app.tree_sel));
    let list = List::new(items)
        .block(focus_block(
            " Channels ".into(),
            app.focus == Focus::Channels,
        ))
        .highlight_style(Style::new().bg(Color::Rgb(40, 40, 60)));
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_messages(f: &mut Frame<'_>, app: &App, area: Rect) {
    let title = match app
        .current
        .and_then(|c| app.channels.iter().find(|x| x.id == c))
    {
        Some(c) => {
            let mut t = format!(
                " {} [{}] {}/{} ",
                truncate(&c.display, 24),
                kind_name(c.kind),
                app.sel.saturating_add(u64::from(app.total > 0)),
                app.total
            );
            t.push_str(&format!("· {} ", app.status.label()));
            if app.mine_only {
                t.push_str("· mine ");
            }
            if app.media_only {
                t.push_str("· media ");
            }
            if let Some(q) = &app.text {
                t.push_str(&format!("· \"{q}\" "));
            }
            if app.anchor.is_some() {
                t.push_str("· RANGE ");
            }
            t
        },
        None => " Messages — select a channel and press Enter ".into(),
    };
    let inner_h = u64::from(area.height.saturating_sub(2));
    let first = app
        .sel
        .saturating_sub(inner_h.saturating_sub(1))
        .max(app.window_start);
    let mut items = Vec::new();
    let mut sel_idx = None;
    for (i, r) in app.rows.iter().enumerate() {
        let idx = app.window_start + i as u64;
        if idx < first || idx >= first + inner_h {
            continue;
        }
        if idx == app.sel {
            sel_idx = Some(items.len());
        }
        let in_range = app
            .anchor
            .is_some_and(|a| idx >= a.min(app.sel) && idx <= a.max(app.sel));
        let a = if r.mark_archive {
            Span::styled(
                "A",
                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled("·", DIM)
        };
        let d = if r.mark_delete {
            Span::styled(
                "D",
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled("·", DIM)
        };
        let st = match (r.deletion.as_deref(), r.live, r.sealed_any, r.pending) {
            (Some("deleted" | "already_gone"), _, _, _) => {
                Span::styled("del ", Style::new().fg(Color::Red))
            },
            (_, Some(false), _, _) => Span::styled("gone", Style::new().fg(Color::Red)),
            (_, _, true, false) => Span::styled("arch", Style::new().fg(Color::Green)),
            (_, _, true, true) => Span::styled("edit", Style::new().fg(Color::Yellow)),
            _ => Span::styled("new ", DIM),
        };
        let mine = app.me == Some(r.author_id);
        let mut spans = vec![
            a,
            d,
            Span::raw(" "),
            st,
            Span::styled(format!(" {} ", short_ts(&r.ts)), DIM),
            Span::styled(
                format!("{:<12}", truncate(&r.author_name, 12)),
                if mine {
                    Style::new().fg(ACCENT)
                } else {
                    Style::new()
                },
            ),
            Span::raw(" "),
            Span::raw(truncate(&r.content.replace('\n', " ⏎ "), 200)),
        ];
        if r.n_media > 0 {
            spans.push(Span::styled(
                format!(" 📎{}", r.n_media),
                Style::new().fg(Color::Magenta),
            ));
        }
        if r.revisions > 1 {
            spans.push(Span::styled(
                format!(" r{}", r.revisions),
                Style::new().fg(Color::Yellow),
            ));
        }
        let mut item = ListItem::new(Line::from(spans));
        if in_range {
            item = item.style(Style::new().bg(Color::Rgb(30, 50, 30)));
        }
        items.push(item);
    }
    let mut state = ListState::default().with_selected(sel_idx);
    let list = List::new(items)
        .block(focus_block(title, app.focus == Focus::Messages))
        .highlight_style(Style::new().bg(Color::Rgb(40, 40, 60)));
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_detail(f: &mut Frame<'_>, app: &App, area: Rect, preview: Option<&Image>) -> Option<Rect> {
    let block = Block::bordered().title(" Message ").border_style(DIM);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let (Some(m), Some(d)) = (app.selected(), app.detail.as_ref()) else {
        return None;
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                m.author_name.clone(),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", short_ts(&m.ts)), DIM),
        ]),
        Line::styled(format!("id {}  type {}", m.id, m.kind), DIM),
    ];
    let status = format!(
        "{}{}{}",
        if m.sealed_any {
            if m.pending {
                "archived (newer edit not yet)"
            } else {
                "archived"
            }
        } else {
            "not archived"
        },
        match m.live {
            Some(true) => " · live on Discord",
            Some(false) => " · gone from Discord",
            None => "",
        },
        m.deletion
            .as_deref()
            .map(|s| format!(" · deletion: {s}"))
            .unwrap_or_default()
    );
    lines.push(Line::styled(
        status,
        Style::new().fg(if m.sealed_any {
            Color::Green
        } else {
            Color::Yellow
        }),
    ));
    if let Some(r) = &d.reply_to {
        lines.push(Line::styled(format!("↪ {}", truncate(r, 120)), DIM));
    }
    lines.push(Line::raw(""));
    for l in m.content.lines() {
        lines.push(Line::raw(l.to_owned()));
    }
    if d.revisions.len() > 1 {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!("{} revisions:", d.revisions.len()),
            Style::new().fg(Color::Yellow),
        ));
        for (i, (c, e, sealed)) in d.revisions.iter().enumerate() {
            lines.push(Line::styled(
                format!(
                    "  r{} {}{}: {}",
                    i + 1,
                    e.as_deref()
                        .map(short_ts)
                        .unwrap_or_else(|| "original".into()),
                    if *sealed { " ✓" } else { "" },
                    truncate(c, 80)
                ),
                DIM,
            ));
        }
    }
    for e in &d.embeds {
        lines.push(Line::styled(truncate(e, 120), Style::new().fg(Color::Blue)));
    }
    if !d.reactions.is_empty() {
        lines.push(Line::styled(d.reactions.join("  "), DIM));
    }
    if !d.blobs.is_empty() {
        lines.push(Line::raw(""));
        for (i, b) in d.blobs.iter().enumerate() {
            let name = b
                .filename
                .clone()
                .unwrap_or_else(|| b.url_key.rsplit('/').next().unwrap_or("").to_owned());
            let state = if b.sha256.is_some() {
                format!(
                    "{} {}",
                    b.content_type.as_deref().unwrap_or("?"),
                    human(b.size.unwrap_or(0))
                )
            } else {
                "not fetched".into()
            };
            let sel = if i == app.blob_sel { "▶ " } else { "  " };
            lines.push(Line::from(vec![
                Span::raw(sel),
                Span::styled(
                    format!("📎 {} ", truncate(&name, 40)),
                    Style::new().fg(Color::Magenta),
                ),
                Span::styled(state, DIM),
            ]));
        }
        lines.push(Line::styled("  o open · [ ] choose · p preview", DIM));
    }
    let text_h = (lines.len() as u16 + 2).min(inner.height);
    let (text_area, img_area) =
        if app.show_preview && preview.is_some() && inner.height > text_h + 4 {
            let [a, b] =
                Layout::vertical([Constraint::Length(text_h), Constraint::Min(4)]).areas(inner);
            (a, Some(b))
        } else {
            (inner, None)
        };
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), text_area);
    if let (Some(img), Some(a)) = (preview, img_area) {
        let fit = karet_fileview::image::fit_rect(a, img.width(), img.height());
        f.render_widget(ImageWidget::new(img), fit);
        return Some(fit);
    }
    None
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn draw_bottom(f: &mut Frame<'_>, app: &App, area: Rect) {
    let [status, log] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    match &app.job {
        Some(j) => {
            let net = j
                .client
                .as_ref()
                .and_then(|c| c.lock().ok().map(|s| s.clone()))
                .map(|s| {
                    format!(
                        " · {} req · {} 429s{}{}",
                        s.requests,
                        s.rate_limited,
                        s.waiting
                            .map(|w| format!(" · waiting: {w}"))
                            .unwrap_or_default(),
                        s.tripped
                            .map(|t| format!(" · STOPPED: {t}"))
                            .unwrap_or_default()
                    )
                })
                .unwrap_or_default();
            let (label, ratio) = match &j.progress {
                Some((l, d, Some(t))) if *t > 0 => (
                    format!("{} {l} {d}/{t}{net}", j.label),
                    (*d as f64 / *t as f64).min(1.0),
                ),
                Some((l, d, _)) => (format!("{} {l} {d}{net}", j.label), 0.0),
                None => (format!("{} …{net}", j.label), 0.0),
            };
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::new().fg(ACCENT).bg(Color::Rgb(20, 20, 30)))
                    .label(format!("{label}  (Esc cancels)"))
                    .ratio(ratio),
                status,
            );
        },
        None => {
            let help = "Tab focus · ↵ open · f fetch · F all DMs · R refresh · space/x mark A/D · v range · a/X mark all · s status · m mine · M media · / search · c commit · L live · D delete · q quit";
            f.render_widget(Paragraph::new(Line::styled(help, DIM)), status);
        },
    }
    let n = usize::from(log.height);
    let lines: Vec<Line<'_>> = app
        .log
        .iter()
        .rev()
        .take(n)
        .rev()
        .map(|l| Line::raw(l.clone()))
        .collect();
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Log ").border_style(DIM)),
        log,
    );
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn draw_dialog(f: &mut Frame<'_>, app: &App, d: &Dialog) {
    let (title, lines, w, h, scroll): (&str, Vec<Line<'_>>, u16, u16, u16) = match d {
        Dialog::Help => (
            "Help",
            HELP.lines().map(|l| Line::raw(l.to_owned())).collect(),
            78,
            34,
            0,
        ),
        Dialog::ConfirmCommit(n) => (
            "Commit",
            vec![
                Line::raw(format!(
                    "Seal {n} archive-marked messages (their staged revisions, reactions and media)"
                )),
                Line::raw(
                    "plus all staged context (users, channels, servers, profiles, audit records)",
                ),
                Line::raw("into a new immutable bundle?"),
                Line::raw(""),
                Line::styled("y / Enter = commit · any other key = cancel", DIM),
            ],
            84,
            8,
            0,
        ),
        Dialog::Search(s) => (
            "Filter text",
            vec![
                Line::raw(format!("{s}▏")),
                Line::styled("Enter apply (empty clears) · Esc cancel", DIM),
            ],
            60,
            4,
            0,
        ),
        Dialog::Raw(s, scroll) => (
            "Raw JSON (latest revision)",
            s.lines().map(|l| Line::raw(l.to_owned())).collect(),
            100,
            40,
            *scroll,
        ),
        Dialog::ConfirmDelete {
            lines,
            count,
            input,
            allow_mod,
            ..
        } => {
            let mut v: Vec<Line<'_>> = vec![Line::styled(
                "Deletion plan for all delete-marked messages:",
                Style::new().add_modifier(Modifier::BOLD),
            )];
            v.extend(lines.iter().map(|l| Line::raw(l.clone())));
            v.push(Line::raw(""));
            v.push(Line::raw(format!(
                "Moderation deletes (others' messages where you have Manage Messages): {}  [Tab toggles]",
                if *allow_mod { "ON" } else { "off" }
            )));
            v.push(Line::raw(""));
            if *count == 0 {
                v.push(Line::styled(
                    "Nothing can be deleted. Esc to close.",
                    Style::new().fg(Color::Yellow),
                ));
            } else {
                v.push(Line::styled(
                    format!("This PERMANENTLY deletes {count} messages from Discord. Type {count} and press Enter:"),
                    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
                v.push(Line::raw(format!("> {input}▏")));
            }
            let h = v.len() as u16 + 2;
            ("Delete", v, 90, h, 0)
        },
    };
    let _ = app;
    let area = centered(f.area(), w, h);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .block(
                Block::bordered()
                    .title(format!(" {title} "))
                    .border_style(Style::new().fg(ACCENT)),
            ),
        area,
    );
}

const HELP: &str = "\
Navigation
  Tab / h l        switch pane          j k ↑ ↓ PgUp PgDn g G   move
  Enter            open channel / raw JSON of message
Fetching (network, conservative pacing, Esc cancels)
  d                discover account, DMs, friends, servers, channels
  f                fetch selected channel (incremental, with media + threads)
  F                fetch all DMs and group DMs
  R                refresh channel: re-page to capture edits & deletions
  P                fetch profiles/avatars of friends and DM partners
Selecting
  space            toggle archive mark      x   toggle delete mark
  v                start/end a range (then space or x applies to range)
  a / A            mark / unmark ALL matching for archive
  X / U            mark / unmark ALL matching for deletion
Filtering
  s                cycle: all · not archived · archived · marked:archive · marked:delete
  m                only my messages         M   only with media
  /                full-text filter
Archive & delete
  c                commit: seal archive-marked messages into a bundle
  L                check which delete-marked messages are still on Discord
  D                plan + confirm deletion (only archived, your own, deletable)
  V                verify all bundles (re-hashes media)
Media
  [ ]              choose attachment       o   open with system viewer
  p                toggle inline preview
  r                reload                  q   quit
Status column:  new · arch(ived) · edit (newer revision not archived) · gone · del
Press any key to close.";
