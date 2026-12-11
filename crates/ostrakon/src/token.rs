//! Token storage: OS keyring, or `DISCORD_TOKEN`. Never arguments, never logs.

use std::io::Write;

use anyhow::Context;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use ostrakon_discord::client::Token;

const SERVICE: &str = "ostrakon";
const USER: &str = "discord-user-token";

fn entry() -> anyhow::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, USER).context("opening the OS keyring")
}

/// Load the token: `DISCORD_TOKEN` first, then the keyring.
pub fn load() -> anyhow::Result<Token> {
    if let Ok(t) = std::env::var("DISCORD_TOKEN")
        && !t.trim().is_empty()
    {
        return Ok(Token::new(t));
    }
    let t = entry()?.get_password().context(
        "no token: run `ostrakon login` (stores it in your OS keyring) or set DISCORD_TOKEN",
    )?;
    Ok(Token::new(t))
}

/// Prompt for the token without echo and store it in the keyring.
pub fn login() -> anyhow::Result<()> {
    eprintln!("Paste your Discord user token (input is hidden), then press Enter.");
    eprintln!("It is stored only in your OS keyring and sent only to discord.com.");
    let t = read_hidden("token: ")?;
    let t = t.trim();
    if t.is_empty() {
        anyhow::bail!("empty token");
    }
    entry()?
        .set_password(t)
        .context("storing token in the keyring")?;
    eprintln!("Saved. Run `ostrakon probe` to check it (read-only, ~10 requests).");
    Ok(())
}

/// Remove the stored token.
pub fn logout() -> anyhow::Result<()> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn read_hidden(prompt: &str) -> anyhow::Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let mut s = String::new();
    let res = (|| -> anyhow::Result<()> {
        loop {
            match crossterm::event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Enter => return Ok(()),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        anyhow::bail!("cancelled")
                    },
                    KeyCode::Backspace => {
                        s.pop();
                    },
                    KeyCode::Char(c) => s.push(c),
                    _ => {},
                },
                Event::Paste(p) => s.push_str(&p),
                _ => {},
            }
        }
    })();
    crossterm::terminal::disable_raw_mode()?;
    eprintln!();
    res.map(|()| s)
}
