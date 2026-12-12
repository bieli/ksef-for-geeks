use std::io::{Write as _, stdout};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use base64::Engine as _;
use clap::Parser;
use ksef_for_geeks::app::{App, Level};
use ksef_for_geeks::backend::{Backend, Cmd, Event};
use ksef_for_geeks::config::{Config, Credentials, LoginRequest, expand_home, parse_context, parse_env};
use ksef_for_geeks::ui;
use ksef_rs::Environment;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, KeyEventKind};
use ratatui::crossterm::execute;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use zeroize::Zeroizing;

/// KSeF For Geeks - a terminal client for KSeF 2.0, the Polish National e-Invoice System.
///
/// To log in without the menu, set KSEF_TOKEN together with --nip and --env.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Log in with this profile from the config file
    #[arg(short, long, conflicts_with = "sandbox")]
    profile: Option<String>,

    /// Start with a random company in the TEST environment
    #[arg(long)]
    sandbox: bool,

    /// Company to log in as (the token comes from KSEF_TOKEN)
    #[arg(long, env = "KSEF_NIP")]
    nip: Option<String>,

    /// test, demo or prod
    #[arg(long, env = "KSEF_ENV", default_value = "test")]
    env: String,

    /// Config file
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Directory of the local invoice archive
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
}

enum Start {
    Menu,
    Profile(usize),
    Login(Box<LoginRequest>),
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let dirs = directories::ProjectDirs::from("", "", "ksef-for-geeks").context("cannot find the home directory")?;
    let config_path = args.config.clone().unwrap_or_else(|| dirs.config_dir().join("config.toml"));
    let config = Config::load(&config_path)?;
    let start = start(&args, &config)?;

    let (tx, rx) = unbounded_channel();
    let download_dir = config
        .download_dir
        .as_deref()
        .map(expand_home)
        .or_else(|| directories::UserDirs::new().and_then(|d| d.download_dir().map(Into::into)));
    let mut backend = Backend {
        tx,
        conn: None,
        data_dir: args.data_dir.unwrap_or_else(|| dirs.data_dir().to_owned()),
        download_dir: download_dir.unwrap_or_else(|| ".".into()),
    };
    let app = App::new(config.profiles);

    // `init` also restores the terminal if the app panics.
    let terminal = ratatui::init();
    let _ = execute!(stdout(), EnableBracketedPaste);
    let result = run(terminal, app, &mut backend, rx, start, &config_path).await;
    let _ = execute!(stdout(), DisableBracketedPaste);
    ratatui::restore();
    backend.shutdown().await;
    result
}

fn start(args: &Args, config: &Config) -> Result<Start> {
    if let Some(name) = &args.profile {
        let index = config.profiles.iter().position(|p| p.name == *name);
        return Ok(Start::Profile(index.ok_or_else(|| anyhow!("no profile `{name}` in the config file"))?));
    }
    if args.sandbox {
        let request = LoginRequest { env: Environment::Test, context: None, credentials: Credentials::Sandbox };
        return Ok(Start::Login(Box::new(request)));
    }
    match (&args.nip, std::env::var("KSEF_TOKEN").map(Zeroizing::new)) {
        (Some(nip), Ok(token)) => Ok(Start::Login(Box::new(LoginRequest {
            env: parse_env(&args.env)?,
            context: Some(parse_context(nip)?),
            credentials: Credentials::Token(token),
        }))),
        _ => Ok(Start::Menu),
    }
}

async fn run(
    mut terminal: DefaultTerminal,
    mut app: App,
    backend: &mut Backend,
    mut events: UnboundedReceiver<(u64, Event)>,
    start: Start,
    config_path: &std::path::Path,
) -> Result<()> {
    // Reading the terminal blocks, so it gets its own thread.
    let (input_tx, mut input) = unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if input_tx.send(e).is_err() {
                break;
            }
        }
    });

    let mut ticks = tokio::time::interval(Duration::from_millis(120));
    let mut cmds = match start {
        Start::Menu => Vec::new(),
        Start::Profile(i) => app.use_profile(i),
        Start::Login(request) => app.start_login(*request),
    };
    let mut redraw = true;
    loop {
        for cmd in cmds.drain(..) {
            match cmd {
                Cmd::Quit => return Ok(()),
                Cmd::Copy { what, text } => {
                    copy(&text).context("cannot write to the terminal")?;
                    app.toast(Level::Ok, format!("{what} copied"));
                }
                cmd => backend.dispatch(app.epoch, cmd),
            }
        }
        if redraw {
            terminal.draw(|f| ui::draw(f, &mut app))?;
        }
        redraw = true;
        tokio::select! {
            e = input.recv() => match e {
                Some(event::Event::Key(k)) if k.kind != KeyEventKind::Release => cmds = app.on_key(k),
                Some(event::Event::Paste(s)) => app.on_paste(&s),
                Some(event::Event::Resize(..)) => {}
                Some(_) => redraw = false,
                None => return Ok(()), // the terminal is gone
            },
            Some((epoch, e)) = events.recv() => {
                if let Event::LoggedIn { conn, .. } = &e {
                    if epoch == app.epoch {
                        backend.conn = Some(conn.clone());
                    } else {
                        // The user gave up on this login: do not leave its session open.
                        let client = conn.client.clone();
                        tokio::spawn(async move { client.logout().await });
                    }
                }
                cmds = app.on_event(epoch, e);
                if app.session.is_some() && let Some(profile) = app.save_profile.take() {
                    match Config::append_profile(config_path, &profile) {
                        Ok(()) => {
                            app.toast(Level::Ok, format!("Profile `{}` saved", profile.name));
                            app.login.profiles.push(profile);
                        }
                        Err(e) => app.toast(Level::Error, format!("Cannot save the profile: {e:#}")),
                    }
                }
            }
            _ = ticks.tick() => redraw = app.on_tick(),
        }
    }
}

/// Uses the clipboard tool of the desktop if there is one. Otherwise asks the
/// terminal itself (OSC 52), which also works over SSH.
fn copy(text: &str) -> std::io::Result<()> {
    let has = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());
    let mut tools: Vec<(&str, &[&str])> = Vec::new();
    if cfg!(target_os = "macos") {
        tools.push(("pbcopy", &[]));
    }
    if has("WAYLAND_DISPLAY") {
        tools.push(("wl-copy", &[]));
    }
    if has("DISPLAY") {
        tools.extend([("xclip", ["-selection", "clipboard"].as_slice()), ("xsel", &["-ib"])]);
    }
    for (tool, args) in tools {
        let child =
            Command::new(tool).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = child {
            let written = child.stdin.take().is_some_and(|mut s| s.write_all(text.as_bytes()).is_ok());
            if written && child.wait().is_ok_and(|s| s.success()) {
                return Ok(());
            }
        }
    }
    let encoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(text));
    let mut out = stdout();
    write!(out, "\x1b]52;c;{}\x07", *encoded)?;
    out.flush()
}
