//! Terminal UI.

mod app;
mod jobs;
mod ui;

use std::io::Write;
use std::time::Duration;

use crossterm::event::Event;
use crossterm::event::KeyEventKind;
use karet_fileview::image::GraphicsProtocol;
use karet_fileview::image::Image;

use crate::engine::NetSettings;
use crate::engine::Workspace;

/// Largest image (bytes) decoded for preview.
const MAX_PREVIEW_BYTES: u64 = 40 << 20;

struct Preview {
    sha: String,
    image: Option<Image>,
}

fn load_preview(app: &app::App, cache: &mut Option<Preview>) {
    let Some(sha) = app.preview_sha() else {
        *cache = None;
        return;
    };
    if cache.as_ref().is_some_and(|p| p.sha == sha) {
        return;
    }
    let path = app.ws.repo.blobs().path(&sha);
    let image = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.len() <= MAX_PREVIEW_BYTES)
        .and_then(|_| std::fs::read(&path).ok())
        .and_then(|b| karet_fileview::image::decode(&b).ok())
        .map(|img| {
            let (w, h) = (img.width(), img.height());
            let s = (512.0 / f64::from(w.max(h).max(1))).min(1.0);
            if s < 1.0 {
                img.resized(
                    ((f64::from(w) * s) as u32).max(1),
                    ((f64::from(h) * s) as u32).max(1),
                )
            } else {
                img
            }
        });
    *cache = Some(Preview { sha, image });
}

/// Run the TUI until the user quits.
pub fn run(ws: Workspace, net: NetSettings) -> anyhow::Result<()> {
    let mut app = app::App::new(ws, net)?;
    let protocol = karet_fileview::image::detect_protocol();
    let mut terminal = ratatui::init();
    // Mouse capture: click, wheel. Terminal text selection then needs Shift.
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    let mut cache: Option<Preview> = None;
    let mut kitty_shown: Option<(String, ratatui::layout::Rect)> = None;
    let res = (|| -> anyhow::Result<()> {
        loop {
            app.poll_jobs();
            load_preview(&app, &mut cache);
            let img = if app.show_preview {
                cache.as_ref().and_then(|p| p.image.as_ref())
            } else {
                None
            };
            let mut drawn = None;
            terminal.draw(|f| {
                let (rect, hits) = ui::draw(f, &app, img);
                drawn = rect;
                app.hits = hits;
            })?;
            if protocol == GraphicsProtocol::Kitty {
                let want = match (drawn, cache.as_ref()) {
                    (Some(r), Some(p)) if app.dialog.is_none() => Some((p.sha.clone(), r)),
                    _ => None,
                };
                if want != kitty_shown {
                    let mut out = std::io::stdout();
                    write!(out, "{}", karet_fileview::image::kitty_delete_all())?;
                    if let (Some((_, r)), Some(img)) = (&want, img) {
                        write!(
                            out,
                            "\x1b[{};{}H{}",
                            r.y + 1,
                            r.x + 1,
                            img.kitty_escape(r.width, r.height)
                        )?;
                    }
                    out.flush()?;
                    kitty_shown = want;
                }
            }
            if app.quit {
                if let Some(c) = app.job.as_ref().and_then(|j| j.cancel.clone()) {
                    c.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                break;
            }
            if crossterm::event::poll(Duration::from_millis(150))? {
                let res = match crossterm::event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
                    Event::Mouse(m) => app.on_mouse(m),
                    _ => Ok(()),
                };
                if let Err(e) = res {
                    app.push_log(format!("error: {e:#}"));
                }
            }
        }
        Ok(())
    })();
    if protocol == GraphicsProtocol::Kitty {
        let _ = write!(
            std::io::stdout(),
            "{}",
            karet_fileview::image::kitty_delete_all()
        );
    }
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    ratatui::restore();
    res
}

/// Render the TUI headlessly after feeding `events` (for tests and docs).
/// Waits for any started job to finish between keys.
pub fn snapshot(
    ws: Workspace,
    net: NetSettings,
    events: &[Event],
    width: u16,
    height: u16,
) -> anyhow::Result<String> {
    let mut app = app::App::new(ws, net)?;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
    for ev in events {
        // Draw first so mouse events hit what is on screen.
        terminal.draw(|f| app.hits = ui::draw(f, &app, None).1)?;
        match ev {
            Event::Key(k) => app.on_key(*k)?,
            Event::Mouse(m) => app.on_mouse(*m)?,
            _ => {},
        }
        while app.job.is_some() {
            app.poll_jobs();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    app.poll_jobs();
    let mut cache = None;
    load_preview(&app, &mut cache);
    let img = cache.as_ref().and_then(|p| p.image.as_ref());
    terminal.draw(|f| {
        ui::draw(f, &app, img);
    })?;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    Ok(out)
}
