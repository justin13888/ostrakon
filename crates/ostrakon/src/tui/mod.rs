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
    let blob = app.selected_blob().filter(|b| {
        b.content_type
            .as_deref()
            .is_some_and(|c| c.starts_with("image/"))
    });
    let Some(sha) = blob.and_then(|b| b.sha256.clone()) else {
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
            terminal.draw(|f| drawn = ui::draw(f, &app, img))?;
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
            if crossterm::event::poll(Duration::from_millis(150))?
                && let Event::Key(k) = crossterm::event::read()?
                && k.kind != KeyEventKind::Release
                && let Err(e) = app.on_key(k)
            {
                app.push_log(format!("error: {e:#}"));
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
    ratatui::restore();
    res
}

/// Render the TUI headlessly after feeding `keys` (for tests and docs).
/// Waits for any started job to finish between keys.
pub fn snapshot(
    ws: Workspace,
    net: NetSettings,
    keys: &[crossterm::event::KeyEvent],
    width: u16,
    height: u16,
) -> anyhow::Result<String> {
    let mut app = app::App::new(ws, net)?;
    for k in keys {
        app.on_key(*k)?;
        while app.job.is_some() {
            app.poll_jobs();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    app.poll_jobs();
    let mut cache = None;
    load_preview(&app, &mut cache);
    let img = cache.as_ref().and_then(|p| p.image.as_ref());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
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
