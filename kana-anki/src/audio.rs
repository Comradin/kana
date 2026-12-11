//! Plays a card's sounds ([sound:x.mp3]) with a player program that is
//! already installed: afplay on macOS; mpv, ffplay, pw-play or paplay on
//! Linux; mpv or ffplay, else PowerShell's media player, on Windows. The
//! sound comes out of the machine kana-anki runs on (over ssh: the remote
//! one).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;

static SOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[sound:([^\]]+)\]").unwrap());

/// The file names of the `[sound:…]` tags in a rendered card side, in order.
pub fn sounds(html: &str) -> Vec<String> {
    SOUND
        .captures_iter(html)
        .map(|c| c[1].trim().to_string())
        // Anki escapes these in the rendered HTML.
        .map(|f| f.replace("&amp;", "&"))
        .filter(|f| !f.is_empty())
        .collect()
}

/// `all` with each of `seen` taken out once (the answer's sounds without
/// the question's, which {{FrontSide}} repeats).
pub fn without(all: &[String], seen: &[String]) -> Vec<String> {
    let mut seen: Vec<&String> = seen.iter().collect();
    all.iter()
        .filter(|f| match seen.iter().position(|s| s == f) {
            Some(i) => {
                seen.remove(i);
                false
            }
            None => true,
        })
        .cloned()
        .collect()
}

/// A command line to play one file: the program and its arguments; `{}`
/// stands for the file, else the file goes last.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerCmd(pub Vec<String>);

impl PlayerCmd {
    fn command(&self, file: &Path) -> Command {
        let file = file.to_string_lossy();
        let mut args: Vec<String> = self.0.iter().map(|a| a.replace("{}", &file)).collect();
        if !self.0.iter().any(|a| a.contains("{}")) {
            args.push(file.into_owned());
        }
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    pub fn name(&self) -> &str {
        &self.0[0]
    }
}

/// `--audio-player "mpv --no-video"`: split on spaces.
pub fn parse_player(s: &str) -> Option<PlayerCmd> {
    let parts: Vec<String> = s.split_whitespace().map(String::from).collect();
    (!parts.is_empty()).then_some(PlayerCmd(parts))
}

/// The first player found on PATH.
pub fn find_player() -> Option<PlayerCmd> {
    let candidates: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["afplay"], MPV, FFPLAY]
    } else if cfg!(windows) {
        &[MPV, FFPLAY]
    } else {
        &[MPV, FFPLAY, &["pw-play"], &["paplay"]]
    };
    for c in candidates {
        if on_path(c[0]) {
            return Some(PlayerCmd(c.iter().map(|s| s.to_string()).collect()));
        }
    }
    if cfg!(windows) && on_path("powershell") {
        return Some(PlayerCmd(vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-Command".into(),
            WINDOWS_PLAY.into(),
        ]));
    }
    None
}

const MPV: &[&str] = &["mpv", "--no-video", "--no-terminal"];
const FFPLAY: &[&str] = &["ffplay", "-nodisp", "-autoexit", "-loglevel", "quiet"];
const WINDOWS_PLAY: &str = "Add-Type -AssemblyName presentationCore; \
    $p = New-Object System.Windows.Media.MediaPlayer; $p.Open([uri]'{}'); $p.Play(); \
    $i = 0; while (-not $p.NaturalDuration.HasTimeSpan -and $i -lt 100) { Start-Sleep -Milliseconds 50; $i++ }; \
    if ($p.NaturalDuration.HasTimeSpan) { Start-Sleep -Milliseconds ([int]$p.NaturalDuration.TimeSpan.TotalMilliseconds + 100) }";

fn on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let p = dir.join(program);
        p.is_file() || (cfg!(windows) && p.with_extension("exe").is_file())
    })
}

/// Plays one list of files at a time; starting another list, or `stop`,
/// ends the one that is playing.
pub struct Player {
    cmd: PlayerCmd,
    media: PathBuf,
    current: Option<Playing>,
}

struct Playing {
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Player {
    pub fn new(cmd: PlayerCmd, media: PathBuf) -> Self {
        Player {
            cmd,
            media,
            current: None,
        }
    }

    pub fn player_name(&self) -> &str {
        self.cmd.name()
    }

    /// Starts playing `files` (names in the media folder) one after another.
    /// Returns the names that are missing from the media folder.
    pub fn play(&mut self, files: &[String]) -> Vec<String> {
        self.stop();
        let (found, missing): (Vec<PathBuf>, Vec<PathBuf>) = files
            .iter()
            .map(|f| self.media.join(f))
            .partition(|p| p.is_file());
        if !found.is_empty() {
            let cancel = Arc::new(AtomicBool::new(false));
            let child = Arc::new(Mutex::new(None));
            let (c, ch, cmd) = (cancel.clone(), child.clone(), self.cmd.clone());
            std::thread::spawn(move || play_all(&cmd, &found, &c, &ch));
            self.current = Some(Playing { cancel, child });
        }
        missing
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.current.take() {
            p.cancel.store(true, Ordering::SeqCst);
            if let Some(child) = p.child.lock().unwrap().as_mut() {
                let _ = child.kill();
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

fn play_all(cmd: &PlayerCmd, files: &[PathBuf], cancel: &AtomicBool, slot: &Mutex<Option<Child>>) {
    for file in files {
        {
            let mut slot = slot.lock().unwrap();
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            match cmd.command(file).spawn() {
                Ok(c) => *slot = Some(c),
                Err(_) => return,
            }
        }
        loop {
            std::thread::sleep(Duration::from_millis(30));
            let mut slot = slot.lock().unwrap();
            let Some(child) = slot.as_mut() else { return };
            match child.try_wait() {
                Ok(None) if !cancel.load(Ordering::SeqCst) => continue,
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                _ => {
                    *slot = None;
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sound_tags() {
        assert_eq!(
            sounds("<div>x</div>[sound:a b.mp3] text [sound:R&amp;B.ogg][anki:tts]x[/anki:tts]"),
            vec!["a b.mp3".to_string(), "R&B.ogg".to_string()]
        );
        assert!(sounds("no sound").is_empty());
    }

    #[test]
    fn answer_sounds_without_the_questions() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(without(&v(&["q", "a", "q"]), &v(&["q"])), v(&["a", "q"]));
        assert_eq!(without(&v(&["a"]), &v(&[])), v(&["a"]));
    }

    #[test]
    fn player_command_line() {
        let p = parse_player("mpv --no-video").unwrap();
        let c = p.command(Path::new("/m/x.mp3"));
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(c.get_program(), "mpv");
        assert_eq!(args, ["--no-video", "/m/x.mp3"]);
        let p = parse_player("play {} -q").unwrap();
        let args: Vec<_> = p
            .command(Path::new("f.mp3"))
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["f.mp3", "-q"]);
        assert!(parse_player("  ").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn plays_files_in_turn_and_stops() {
        let dir = std::env::temp_dir().join(format!("kana-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mp3"), b"").unwrap();
        std::fs::write(dir.join("b.mp3"), b"").unwrap();
        let log = dir.join("log");
        let script = format!("echo \"$0\" >> {}", log.display());
        let cmd = PlayerCmd(vec!["sh".into(), "-c".into(), script]);
        let mut p = Player::new(cmd, dir.clone());
        let missing = p.play(&["a.mp3".into(), "gone.mp3".into(), "b.mp3".into()]);
        assert_eq!(missing, ["gone.mp3"]);
        std::thread::sleep(Duration::from_millis(500));
        let played = std::fs::read_to_string(&log).unwrap();
        assert!(
            played.contains("a.mp3") && played.contains("b.mp3"),
            "{played}"
        );
        assert!(played.find("a.mp3") < played.find("b.mp3"));

        let slow = PlayerCmd(vec!["sh".into(), "-c".into(), "sleep 5".into()]);
        let mut p = Player::new(slow, dir.clone());
        p.play(&["a.mp3".into()]);
        std::thread::sleep(Duration::from_millis(100));
        let t = std::time::Instant::now();
        p.stop();
        assert!(t.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
