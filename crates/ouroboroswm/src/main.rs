use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

mod compositor;
mod cursor;
mod drm;
mod idle;
mod ipc;
mod layer;
mod presenter;
mod recovery;
mod screencopy;
mod settings;
mod window;
mod workspace;
mod xwayland;

use ouroboroswm_config::ReloadableConfig;
use ouroboroswm_renderer::DamageTracker;
use settings::{ConfigInput, ConfigPaths};
use workspace::{Demo, DesktopConfig, ppm_bytes};

const DEFAULT_CONFIG: &str = include_str!("../../../assets/default.lua");

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run,
    Compositor,
    Window,
    Drm,
    Capture(PathBuf),
    CheckConfig(PathBuf),
    DumpFrame(PathBuf),
    InitConfig { force: bool },
}

fn main() {
    if let Err(error) = run(std::env::args().skip(1)) {
        eprintln!("ouroboroswm: {error}");
        std::process::exit(1);
    }
}

fn run(args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    match parse_args(args)? {
        Command::CheckConfig(path) => {
            let source = std::fs::read_to_string(path)?;
            let mut config = ReloadableConfig::new()?;
            config.load(&source)?;
            println!("config ok");
        }
        Command::Compositor => {
            let (desktop, config) = load_config()?;
            compositor::run(&desktop, Some(&config), None)?;
        }
        Command::Window => {
            let (desktop, config) = load_config()?;
            window::run(&desktop, &config)?;
        }
        Command::Drm => {
            let (desktop, config) = load_config()?;
            drm::run(&desktop, &config)?;
        }
        Command::Capture(path) => {
            let (desktop, config) = load_config()?;
            compositor::run(&desktop, Some(&config), Some(&path))?;
        }
        Command::Run => {
            let (desktop, config) = load_config()?;
            let demo = Demo::build_with_source(&desktop, &config.source)?;

            let mut damage = DamageTracker::new();
            damage.add(demo.workspace.tree.object(demo.workspace.root)?.rect());
            let frame_damage = damage.take();

            println!(
                "{}: {} objects, panel `{}`, window `{}`, root `{}`, damage regions {}",
                desktop.name,
                demo.workspace.tree.len(),
                demo.workspace.panel,
                demo.window,
                demo.workspace.root,
                frame_damage.regions.len()
            );
            println!(
                "panel background: {}",
                demo.workspace
                    .panel_style
                    .get("background")
                    .and_then(Value::as_str)
                    .unwrap_or("<unset>")
            );
        }
        Command::DumpFrame(path) => {
            let (desktop, config) = load_config()?;
            let mut demo = Demo::build_with_source(&desktop, &config.source)?;
            let frame = demo.render(&desktop)?;
            std::fs::write(&path, ppm_bytes(&frame))?;
            println!(
                "wrote {} ({}x{})",
                path.display(),
                frame.width(),
                frame.height()
            );
        }
        Command::InitConfig { force } => {
            let path = ConfigPaths::from_env().base;
            write_default_config(&path, DEFAULT_CONFIG, force)?;
            println!("wrote {}", path.display());
        }
    }
    Ok(())
}

/// Writes the embedded default config to `path`, creating parent directories.
///
/// An existing file is only replaced with `force`; otherwise the bootstrap is
/// idempotent and reports where the user's config already lives.
fn write_default_config(path: &Path, source: &str, force: bool) -> io::Result<()> {
    if path.exists() && !force {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} already exists (use --force to overwrite)",
                path.display()
            ),
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, source)
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command, Box<dyn Error>> {
    match args.next().as_deref() {
        None => Ok(Command::Run),
        Some("--compositor") => Ok(Command::Compositor),
        Some("--window") => Ok(Command::Window),
        Some("--drm") => {
            if args.next().is_some() {
                return Err("unexpected trailing arguments".into());
            }
            Ok(Command::Drm)
        }
        Some("--capture") => {
            let path = args.next().ok_or("--capture requires a path")?;
            if args.next().is_some() {
                return Err("unexpected trailing arguments".into());
            }
            Ok(Command::Capture(PathBuf::from(path)))
        }
        Some("--check-config") => {
            let path = args.next().ok_or("--check-config requires a path")?;
            if args.next().is_some() {
                return Err("unexpected trailing arguments".into());
            }
            Ok(Command::CheckConfig(PathBuf::from(path)))
        }
        Some("--dump-frame") => {
            let path = args.next().ok_or("--dump-frame requires a path")?;
            if args.next().is_some() {
                return Err("unexpected trailing arguments".into());
            }
            Ok(Command::DumpFrame(PathBuf::from(path)))
        }
        Some("--init-config") => {
            let force = match args.next().as_deref() {
                None => false,
                Some("--force") => {
                    if args.next().is_some() {
                        return Err("unexpected trailing arguments".into());
                    }
                    true
                }
                Some(other) => {
                    return Err(format!("unknown argument for --init-config: {other}").into());
                }
            };
            Ok(Command::InitConfig { force })
        }
        Some(other) => Err(format!("unknown argument: {other}").into()),
    }
}

fn load_config() -> Result<(DesktopConfig, ConfigInput), Box<dyn Error>> {
    let paths = ConfigPaths::from_env();
    let config = ConfigInput::load(paths, DEFAULT_CONFIG)?;
    let mut runtime = ReloadableConfig::new()?;
    runtime.load(&config.source)?;
    let desktop = DesktopConfig::from_runtime(runtime.current())?;
    Ok((desktop, config))
}

#[cfg(test)]
mod tests {
    use super::{Command, DEFAULT_CONFIG, parse_args, write_default_config};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ouroboroswm-init-config-{}-{name}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn parses_run_and_check_config_commands() {
        assert_eq!(parse_args(std::iter::empty()).unwrap(), Command::Run);
        assert_eq!(
            parse_args(["--compositor"].into_iter().map(str::to_owned)).unwrap(),
            Command::Compositor
        );
        assert_eq!(
            parse_args(["--window"].into_iter().map(str::to_owned)).unwrap(),
            Command::Window
        );
        assert_eq!(
            parse_args(["--drm"].into_iter().map(str::to_owned)).unwrap(),
            Command::Drm
        );
        assert_eq!(
            parse_args(["--capture", "frame.ppm"].into_iter().map(str::to_owned)).unwrap(),
            Command::Capture(PathBuf::from("frame.ppm"))
        );
        assert_eq!(
            parse_args(
                ["--check-config", "theme.lua"]
                    .into_iter()
                    .map(str::to_owned)
            )
            .unwrap(),
            Command::CheckConfig(PathBuf::from("theme.lua"))
        );
        assert_eq!(
            parse_args(["--dump-frame", "frame.ppm"].into_iter().map(str::to_owned)).unwrap(),
            Command::DumpFrame(PathBuf::from("frame.ppm"))
        );
        assert_eq!(
            parse_args(["--init-config"].into_iter().map(str::to_owned)).unwrap(),
            Command::InitConfig { force: false }
        );
        assert_eq!(
            parse_args(["--init-config", "--force"].into_iter().map(str::to_owned)).unwrap(),
            Command::InitConfig { force: true }
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse_args(["--capture"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--capture", "a", "b"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--check-config"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--check-config", "a", "b"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--dump-frame"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--dump-frame", "a", "b"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--drm", "extra"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args(["--init-config", "--git"].into_iter().map(str::to_owned)).is_err());
        assert!(
            parse_args(
                ["--init-config", "--force", "extra"]
                    .into_iter()
                    .map(str::to_owned)
            )
            .is_err()
        );
        assert!(parse_args(["--unknown"].into_iter().map(str::to_owned)).is_err());
    }

    #[test]
    fn init_config_creates_parents_and_refuses_to_overwrite() {
        let root = temp_path("ok");
        let path = root.join("ouroboroswm").join("init.lua");

        write_default_config(&path, DEFAULT_CONFIG, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);

        let error = write_default_config(&path, "other", false).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);

        write_default_config(&path, "other", true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "other");

        fs::remove_dir_all(&root).unwrap();
    }
}
