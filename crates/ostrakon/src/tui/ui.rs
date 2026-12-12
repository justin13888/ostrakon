//! Drawing. Every interactive element records where it was drawn in
//! [`Hits`], so mouse clicks map to exactly what is on screen.

use crossterm::event::KeyCode;
use karet_fileview::image::Image;
use karet_fileview::image::ImageWidget;
use ostrakon_index::PersonRow;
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
use ratatui::widgets::BorderType;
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
use super::app::InfoTab;
use super::app::TreeItem;
use crate::cli::kind_name;
use crate::cli::truncate;

/// Secondary text: light grey stays readable on dark and light themes.
const SECONDARY: Style = Style::new().fg(Color::Gray);
const ACCENT: Color = Color::Cyan;

/// Where interactive things were drawn (for mouse hit-testing).
#[derive(Debug, Default, Clone)]
pub struct Hits {
    /// Conversation list (inner area) and its first visible row.
    pub channels: Rect,
    /// First visible tree row.
    pub channels_offset: usize,
    /// Message list (inner area).
    pub messages: Rect,
    /// Index of the first visible message.
    pub messages_first: u64,
    /// Detail pane (whole).
    pub detail: Rect,
    /// Detail tabs.
    pub tabs: Vec<(Rect, InfoTab)>,
    /// People rows in the People tab.
    pub people: Vec<(Rect, usize)>,
    /// Attachment rows in the Message tab.
    pub blobs: Vec<(Rect, usize)>,
    /// Toolbar buttons and the key each one presses.
    pub buttons: Vec<(Rect, KeyCode)>,
    /// Open dialog.
    pub dialog: Option<Rect>,
}

/// Highlight for the selected row: reversed (maximum contrast on any
/// theme) when the pane has focus, underlined otherwise.
fn selected_style(focused: bool) -> Style {
    if focused {
        Style::new()
            .add_modifier(Modifier::REVERSED)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new()
            .add_modifier(Modifier::UNDERLINED)
            .add_modifier(Modifier::BOLD)
    }
}

fn focus_block(title: String, focused: bool) -> Block<'static> {
    let b = Block::bordered().title(title);
    if focused {
        b.border_type(BorderType::Thick)
            .border_style(Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
    } else {
        b.border_style(SECONDARY)
    }
}

fn short_ts(ts: &str) -> String {
    ts.get(..16)
        .map(|s| s.replace('T', " "))
        .unwrap_or_else(|| ts.to_owned())
}

/// Draw the whole UI. Returns where an image was drawn, and the hit map.
pub fn draw(f: &mut Frame<'_>, app: &App, preview: Option<&Image>) -> (Option<Rect>, Hits) {
    let mut hits = Hits::default();
    let [top, body, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(7),
    ])
    .areas(f.area());
    draw_top(f, app, top);
    let [left, mid, right] = Layout::horizontal([
        Constraint::Percentage(24),
        Constraint::Percentage(44),
        Constraint::Percentage(32),
    ])
    .areas(body);
    draw_tree(f, app, left, &mut hits);
    draw_messages(f, app, mid, &mut hits);
    let rect = draw_detail(f, app, right, preview, &mut hits);
    draw_bottom(f, app, bottom, &mut hits);
    if let Some(d) = &app.dialog {
        hits.dialog = Some(draw_dialog(f, d));
    }
    (rect, hits)
}

fn draw_top(f: &mut Frame<'_>, app: &App, area: Rect) {
    let s = &app.stats;
    let line = Line::from(vec![
        Span::styled(
            " ostrakon ",
            Style::new()
                .bg(ACCENT)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        ),
        if app.ws.read_only() {
            Span::styled(
                " READ-ONLY (another ostrakon is writing · r reloads) ",
                Style::new()
                    .bg(Color::Yellow)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw("")
        },
        Span::raw(format!(" {}  ", app.ws.repo.root().display())),
        Span::styled(
            format!(
                "{} messages, {} archived · {} not yet sealed · {} files  ",
                s.messages, s.messages_sealed, s.unsealed, s.blobs
            ),
            SECONDARY,
        ),
        if s.gaps > 0 {
            Span::styled(format!("gaps {} ", s.gaps), Style::new().fg(Color::Yellow))
        } else {
            Span::raw("")
        },
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn draw_tree(f: &mut Frame<'_>, app: &App, area: Rect, hits: &mut Hits) {
    let focused = app.focus == Focus::Channels;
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
                    "└ "
                } else if c.kind == 3 {
                    "👥 "
                } else if c.kind == 1 {
                    "@ "
                } else {
                    "# "
                };
                let active = app.current == Some(c.id);
                let name = app.chan_names.get(*i).unwrap_or(&c.display);
                let mut spans = vec![Span::styled(
                    format!(
                        "{}{prefix}{}",
                        if active { "▶" } else { " " },
                        truncate(name, 24)
                    ),
                    if active {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                )];
                if c.messages > 0 {
                    spans.push(Span::styled(format!(" {}", c.messages), SECONDARY));
                    if c.marked_delete > 0 {
                        spans.push(Span::styled(
                            format!(" ✗{}", c.marked_delete),
                            Style::new().fg(Color::LightRed),
                        ));
                    }
                }
                if c.error.is_some() {
                    spans.push(Span::styled(" !", Style::new().fg(Color::LightRed)));
                }
                ListItem::new(Line::from(spans))
            },
        })
        .collect();
    let title = match &app.chan_filter {
        Some(q) => format!(
            " Conversations · \"{q}\" ({}) ",
            app.tree.len().saturating_sub(1)
        ),
        None => " Conversations · / find ".into(),
    };
    let block = focus_block(title, focused);
    hits.channels = block.inner(area);
    let mut state = ListState::default().with_selected(Some(app.tree_sel));
    let list = List::new(items)
        .block(block)
        .highlight_style(selected_style(focused));
    f.render_stateful_widget(list, area, &mut state);
    hits.channels_offset = state.offset();
}

fn draw_messages(f: &mut Frame<'_>, app: &App, area: Rect, hits: &mut Hits) {
    let focused = app.focus == Focus::Messages;
    let title = match app
        .current
        .and_then(|c| app.channels.iter().position(|x| x.id == c))
    {
        Some(i) => {
            let c = &app.channels[i];
            let name = app.chan_names.get(i).unwrap_or(&c.display);
            let mut t = format!(
                " {} [{}] {}/{} ",
                truncate(name, 24),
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
        None => " Messages · click a conversation ".into(),
    };
    let block = focus_block(title, focused);
    let inner = block.inner(area);
    hits.messages = inner;
    let inner_h = u64::from(inner.height);
    let first = app
        .sel
        .saturating_sub(inner_h.saturating_sub(1))
        .max(app.window_start);
    hits.messages_first = first;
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
                Style::new()
                    .fg(Color::LightGreen)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(" ")
        };
        let d = if r.mark_delete {
            Span::styled(
                "D",
                Style::new()
                    .fg(Color::LightRed)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(" ")
        };
        let st = match (r.deletion.as_deref(), r.live, r.sealed_any, r.pending) {
            (Some("deleted" | "already_gone"), _, _, _) => {
                Span::styled("del ", Style::new().fg(Color::LightRed))
            },
            (_, Some(false), _, _) => Span::styled("gone", Style::new().fg(Color::LightRed)),
            (_, _, true, false) => Span::styled("  ✓ ", Style::new().fg(Color::LightGreen)),
            (_, _, true, true) => Span::styled("edit", Style::new().fg(Color::Yellow)),
            _ => Span::styled("new ", SECONDARY),
        };
        let mine = app.me == Some(r.author_id);
        let author = app
            .persons
            .get(&r.author_id)
            .map(PersonRow::display)
            .unwrap_or_else(|| r.author_name.clone());
        let mut spans = vec![
            a,
            d,
            st,
            Span::styled(format!(" {} ", short_ts(&r.ts)), SECONDARY),
            Span::styled(
                format!("{:<12}", truncate(if mine { "me" } else { &author }, 12)),
                if mine {
                    Style::new().fg(ACCENT)
                } else {
                    Style::new().add_modifier(Modifier::BOLD)
                },
            ),
            Span::raw(" "),
            Span::raw(truncate(&r.content.replace('\n', " ⏎ "), 200)),
        ];
        if r.n_media > 0 {
            spans.push(Span::styled(
                format!(" 📎{}", r.n_media),
                Style::new().fg(Color::LightMagenta),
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
            item = item.style(Style::new().bg(Color::Green).fg(Color::Black));
        }
        items.push(item);
    }
    let mut state = ListState::default().with_selected(sel_idx);
    let list = List::new(items)
        .block(block)
        .highlight_style(selected_style(focused));
    f.render_stateful_widget(list, area, &mut state);
}

fn tab_title(app: &App, area: Rect, hits: &mut Hits) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    let mut x = area.x + 2;
    for (tab, label) in [
        (InfoTab::Message, " Message "),
        (InfoTab::People, " People (i) "),
    ] {
        let w = label.chars().count() as u16;
        hits.tabs.push((Rect::new(x, area.y, w, 1), tab));
        x += w + 1;
        spans.push(Span::styled(
            label,
            if app.info == tab {
                Style::new()
                    .bg(ACCENT)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().add_modifier(Modifier::UNDERLINED)
            },
        ));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

fn draw_detail(
    f: &mut Frame<'_>,
    app: &App,
    area: Rect,
    preview: Option<&Image>,
    hits: &mut Hits,
) -> Option<Rect> {
    hits.detail = area;
    let block = Block::bordered()
        .title(tab_title(app, area, hits))
        .border_style(SECONDARY);
    let inner = block.inner(area);
    f.render_widget(block, area);
    match app.info {
        InfoTab::Message => draw_message_detail(f, app, inner, preview, hits),
        InfoTab::People => draw_people(f, app, inner, preview, hits),
    }
}

fn draw_image(f: &mut Frame<'_>, img: &Image, area: Rect) -> Rect {
    let fit = karet_fileview::image::fit_rect(area, img.width(), img.height());
    f.render_widget(ImageWidget::new(img), fit);
    fit
}

fn draw_message_detail(
    f: &mut Frame<'_>,
    app: &App,
    inner: Rect,
    preview: Option<&Image>,
    hits: &mut Hits,
) -> Option<Rect> {
    let (Some(m), Some(d)) = (app.selected(), app.detail.as_ref()) else {
        f.render_widget(
            Paragraph::new(Line::styled("Select a message to see it here.", SECONDARY)),
            inner,
        );
        return None;
    };
    let author = app
        .persons
        .get(&m.author_id)
        .map(PersonRow::display)
        .unwrap_or_else(|| m.author_name.clone());
    let mut lines = vec![
        Line::from(vec![
            Span::styled(author, Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}", short_ts(&m.ts)), SECONDARY),
        ]),
        Line::styled(
            format!(
                "{}{}{}",
                if m.sealed_any {
                    if m.pending {
                        "archived (a newer edit is not yet)"
                    } else {
                        "✓ archived"
                    }
                } else {
                    "not archived"
                },
                match m.live {
                    Some(true) => " · still on Discord",
                    Some(false) => " · gone from Discord",
                    None => "",
                },
                m.deletion
                    .as_deref()
                    .map(|s| format!(" · deletion: {s}"))
                    .unwrap_or_default()
            ),
            Style::new().fg(if m.sealed_any {
                Color::LightGreen
            } else {
                Color::Yellow
            }),
        ),
    ];
    if let Some(r) = &d.reply_to {
        lines.push(Line::styled(format!("↪ {}", truncate(r, 120)), SECONDARY));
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
                SECONDARY,
            ));
        }
    }
    for e in &d.embeds {
        lines.push(Line::styled(
            truncate(e, 120),
            Style::new().fg(Color::LightBlue),
        ));
    }
    if !d.reactions.is_empty() {
        lines.push(Line::raw(d.reactions.join("  ")));
    }
    lines.push(Line::styled(
        format!("id {} · Enter: raw JSON", m.id),
        SECONDARY,
    ));
    let n_blobs = d.blobs.len() as u16;
    let blob_h = if n_blobs > 0 { (n_blobs + 1).min(8) } else { 0 };
    let want_img = app.show_preview && preview.is_some();
    let [text_area, blob_area, img_area] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(blob_h),
        Constraint::Percentage(if want_img { 50 } else { 0 }),
    ])
    .areas(inner);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), text_area);
    if n_blobs > 0 {
        let mut rows = vec![Line::styled(
            "Attachments · click to choose, click again to open",
            SECONDARY,
        )];
        for (i, b) in d.blobs.iter().enumerate().take(usize::from(blob_h) - 1) {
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
                "not downloaded".into()
            };
            let selected = i == app.blob_sel;
            let style = if selected {
                selected_style(true)
            } else {
                Style::new()
            };
            hits.blobs.push((
                Rect::new(blob_area.x, blob_area.y + 1 + i as u16, blob_area.width, 1),
                i,
            ));
            rows.push(Line::from(vec![
                Span::styled(format!("📎 {} ", truncate(&name, 36)), style),
                Span::styled(state, SECONDARY),
            ]));
        }
        f.render_widget(Paragraph::new(rows), blob_area);
    }
    match (preview, want_img) {
        (Some(img), true) if img_area.height >= 3 => Some(draw_image(f, img, img_area)),
        _ => None,
    }
}

fn relationship(k: Option<u8>) -> &'static str {
    match k {
        Some(1) => "friend",
        Some(2) => "blocked",
        Some(3) => "incoming friend request",
        Some(4) => "outgoing friend request",
        Some(5) => "implicit (suggested)",
        Some(_) => "other relationship",
        None => "not a friend",
    }
}

fn draw_people(
    f: &mut Frame<'_>,
    app: &App,
    inner: Rect,
    preview: Option<&Image>,
    hits: &mut Hits,
) -> Option<Rect> {
    if app.people.is_empty() {
        f.render_widget(
            Paragraph::new(Line::styled(
                "Open a conversation to see who is in it.",
                SECONDARY,
            )),
            inner,
        );
        return None;
    }
    let list_h = (app.people.len() as u16 + 1)
        .min(8)
        .min(inner.height / 3)
        .max(2);
    let [list_area, text_area, img_area] = Layout::vertical([
        Constraint::Length(list_h),
        Constraint::Min(6),
        Constraint::Percentage(if app.show_preview { 35 } else { 0 }),
    ])
    .areas(inner);
    let mut rows = vec![Line::styled(
        match app.people.len() {
            1 => "1 person".to_owned(),
            n => format!("{n} people · click to choose"),
        },
        SECONDARY,
    )];
    for (i, p) in app.people.iter().enumerate().take(usize::from(list_h) - 1) {
        hits.people.push((
            Rect::new(list_area.x, list_area.y + 1 + i as u16, list_area.width, 1),
            i,
        ));
        let style = if i == app.person_sel {
            selected_style(true)
        } else {
            Style::new()
        };
        rows.push(Line::from(vec![
            Span::styled(format!("{} ", p.display()), style),
            Span::styled(
                p.username
                    .as_deref()
                    .map(|u| format!("@{u}"))
                    .unwrap_or_default(),
                SECONDARY,
            ),
        ]));
    }
    f.render_widget(Paragraph::new(rows), list_area);
    let p = app.people.get(app.person_sel)?;
    let field = |k: &str, v: Option<String>| -> Option<Line<'static>> {
        v.filter(|s| !s.is_empty()).map(|v| {
            Line::from(vec![
                Span::styled(format!("{k:<14}"), SECONDARY),
                Span::raw(v),
            ])
        })
    };
    let mut lines: Vec<Line<'static>> = vec![Line::styled(
        p.display(),
        Style::new().add_modifier(Modifier::BOLD),
    )];
    lines.extend(
        [
            field("Display name", p.global_name.clone()),
            field("Username", p.username.as_ref().map(|u| format!("@{u}"))),
            field("Old username", p.legacy_username.clone()),
            field(
                "Relationship",
                Some(format!(
                    "{}{}",
                    relationship(p.relationship),
                    p.since
                        .as_deref()
                        .map(|s| format!(" since {}", s.get(..10).unwrap_or(s)))
                        .unwrap_or_default()
                )),
            ),
            field("Your nickname", p.nickname.clone()),
            field("Your note", p.note.clone()),
            field("Pronouns", p.pronouns.clone()),
            field(
                "Mutuals",
                match (p.mutual_friends, p.mutual_guilds) {
                    (None, None) => None,
                    (a, b) => Some(format!(
                        "{} friends · {} servers",
                        a.map_or("?".into(), |n| n.to_string()),
                        b.map_or("?".into(), |n| n.to_string())
                    )),
                },
            ),
            field("User id", Some(p.id.to_string())),
        ]
        .into_iter()
        .flatten(),
    );
    if let Some(bio) = p.bio.as_deref().filter(|b| !b.is_empty()) {
        lines.push(Line::styled("Bio", SECONDARY));
        lines.extend(bio.lines().map(|l| Line::raw(format!("  {l}"))));
    }
    if !p.connections.is_empty() {
        lines.push(Line::styled("Connections", SECONDARY));
        for (t, n, v) in &p.connections {
            lines.push(Line::raw(format!(
                "  {t}: {n}{}",
                if *v { " ✓" } else { "" }
            )));
        }
    }
    if !p.has_profile {
        lines.push(Line::styled(
            "Profile not fetched yet (press P to fetch profiles).",
            Style::new().fg(Color::Yellow),
        ));
    }
    if p.avatar_sha.is_none() {
        lines.push(Line::styled("No archived profile picture.", SECONDARY));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), text_area);
    match preview {
        Some(img) if app.show_preview && img_area.height >= 3 => Some(draw_image(f, img, img_area)),
        _ => None,
    }
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// Toolbar: (label, key it presses).
const BUTTONS: [(&str, KeyCode); 9] = [
    ("Find /", KeyCode::Char('/')),
    ("Mine m", KeyCode::Char('m')),
    ("Media M", KeyCode::Char('M')),
    ("Status s", KeyCode::Char('s')),
    ("People i", KeyCode::Char('i')),
    ("Open o", KeyCode::Char('o')),
    ("Raw ↵", KeyCode::Enter),
    ("Help ?", KeyCode::Char('?')),
    ("Quit q", KeyCode::Char('q')),
];

fn draw_bottom(f: &mut Frame<'_>, app: &App, area: Rect, hits: &mut Hits) {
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
                    .gauge_style(Style::new().fg(ACCENT).bg(Color::Black))
                    .label(format!("{label}  (Esc cancels)"))
                    .ratio(ratio),
                status,
            );
        },
        None => {
            let mut spans = Vec::new();
            let mut x = status.x;
            for (label, key) in BUTTONS {
                let text = format!(" {label} ");
                let w = text.chars().count() as u16;
                if x + w > status.x + status.width {
                    break;
                }
                hits.buttons.push((Rect::new(x, status.y, w, 1), key));
                spans.push(Span::styled(
                    text,
                    Style::new().bg(Color::Gray).fg(Color::Black),
                ));
                spans.push(Span::raw(" "));
                x += w + 1;
            }
            f.render_widget(Paragraph::new(Line::from(spans)), status);
        },
    }
    let n = usize::from(log.height.saturating_sub(2));
    let lines: Vec<Line<'_>> = app
        .log
        .iter()
        .rev()
        .take(n)
        .rev()
        .map(|l| Line::raw(l.clone()))
        .collect();
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Log ").border_style(SECONDARY)),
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

fn draw_dialog(f: &mut Frame<'_>, d: &Dialog) -> Rect {
    let (title, lines, w, h, scroll): (&str, Vec<Line<'_>>, u16, u16, u16) = match d {
        Dialog::Help => (
            "Help · click or press any key to close",
            HELP.lines().map(|l| Line::raw(l.to_owned())).collect(),
            80,
            38,
            0,
        ),
        Dialog::ConfirmCommit(n) => (
            "Commit",
            vec![
                Line::raw(format!(
                    "Seal {n} archive-marked messages (their staged revisions, reactions and media)"
                )),
                Line::raw(
                    "plus all staged context (users, conversations, profiles, notes, audit records)",
                ),
                Line::raw("into a new immutable bundle?"),
                Line::raw(""),
                Line::styled("y / Enter = commit · any other key = cancel", SECONDARY),
            ],
            84,
            8,
            0,
        ),
        Dialog::Search(s) => (
            "Search message text",
            vec![
                Line::raw(format!("{s}▏")),
                Line::styled("Enter apply (empty clears) · Esc cancel", SECONDARY),
            ],
            60,
            4,
            0,
        ),
        Dialog::FindChannel(s) => (
            "Find conversation (name, @username, nickname)",
            vec![
                Line::raw(format!("{s}▏")),
                Line::styled("filters as you type · Enter keep · Esc clear", SECONDARY),
            ],
            60,
            4,
            0,
        ),
        Dialog::Raw(s, scroll) => (
            "Raw JSON (latest revision) · scroll with wheel or ↑↓ · Esc closes",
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
            if *allow_mod {
                v.push(Line::raw("Moderation deletes: ON  [Tab toggles]"));
            }
            v.push(Line::raw(""));
            if *count == 0 {
                v.push(Line::styled(
                    "Nothing can be deleted. Esc to close.",
                    Style::new().fg(Color::Yellow),
                ));
            } else {
                v.push(Line::styled(
                    format!("This PERMANENTLY deletes {count} messages from Discord. Type {count} and press Enter:"),
                    Style::new().fg(Color::LightRed).add_modifier(Modifier::BOLD),
                ));
                v.push(Line::raw(format!("> {input}▏")));
            }
            let h = v.len() as u16 + 2;
            ("Delete", v, 90, h, 0)
        },
    };
    let area = centered(f.area(), w, h);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .block(
                Block::bordered()
                    .border_type(BorderType::Thick)
                    .title(format!(" {title} "))
                    .border_style(Style::new().fg(ACCENT)),
            ),
        area,
    );
    area
}

const HELP: &str = "\
Mouse
  click a conversation   open it          click a message      select it
  wheel                  scroll the list under the pointer
  click a tab            Message / People  click an attachment  choose; again: open
  toolbar at the bottom  same as the keys shown on each button
Keyboard
  Tab / ← →        switch pane          ↑ ↓ j k PgUp PgDn g G   move
  Enter            open conversation / raw JSON of message
  /                find conversation (in the list) or search messages
  i                Message / People tab        [ ]  choose attachment or person
  o                open attachment       p   toggle picture preview
Fetching (network, conservative pacing, Esc cancels)
  f                fetch selected conversation (incremental, with media)
  F                fetch all DMs and group DMs
  R                refresh conversation: re-page to capture edits & deletions
  P                fetch profiles, notes, avatars of everyone you talk to
Selecting
  space            toggle archive mark      x   toggle delete mark
  v                start/end a range (then space or x applies to range)
  a / A            mark / unmark ALL matching for archive
  X / U            mark / unmark ALL matching for deletion
Filtering
  s                cycle: all · not archived · archived · marked:archive · marked:delete
  m                only my messages         M   only with media
Archive & delete
  c                commit: seal archive-marked messages into a bundle
  L                check which delete-marked messages are still on Discord
  D                plan + confirm deletion (only archived, your own, deletable)
  V                verify all bundles (re-hashes media)
  r                reload                  q   quit
Status column:  new · ✓ archived · edit (newer revision not archived) · gone · del";
