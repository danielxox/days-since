use chrono::{
    DateTime, FixedOffset, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone,
};
use directories::ProjectDirs;
use image::GenericImageView;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Handle, Status, ToolTip, Tray, TrayMethods};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use tokio::sync::mpsc;
use tokio::time::{self, Duration, MissedTickBehavior};

const APP_ID: &str = env!("CARGO_PKG_NAME");
const APP_TITLE: &str = "Sober Tray";
const CONFIG_FILE_NAME: &str = "config.json";
const INPUT_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const INPUT_HELP_TEXT: &str = "Enter your sober start in local time.

Accepted formats:
- YYYY-MM-DD
- YYYY-MM-DD HH:MM
- YYYY-MM-DD HH:MM:SS
- RFC3339 with offset";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AppConfig {
    start_at: DateTime<FixedOffset>,
}

#[derive(Clone)]
struct SoberTray {
    command_tx: mpsc::UnboundedSender<AppCommand>,
    now: DateTime<Local>,
    start_at: DateTime<FixedOffset>,
}

#[derive(Clone, Copy, Debug)]
enum AppCommand {
    EditStart,
    Quit,
    ResetToNow,
    ShowTimer,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn Error>> {
    let config_path = config_path()?;
    let config = load_or_create_config(&config_path)?;
    let mut start_at = config.start_at;

    let (command_tx, mut command_rx) = mpsc::unbounded_channel();
    let tray = SoberTray {
        command_tx: command_tx.clone(),
        now: Local::now(),
        start_at,
    };

    let handle = tray.assume_sni_available(true).spawn().await?;
    let mut ticker = time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if refresh_now(&handle).await.is_err() {
                    break;
                }
            }
            message = command_rx.recv() => {
                let Some(command) = message else {
                    break;
                };

                match command {
                    AppCommand::EditStart => {
                        if let Some(updated) =
                            edit_start_at(start_at).await.map_err(std::io::Error::other)?
                        {
                            save_config(&config_path, &AppConfig { start_at: updated })?;
                            start_at = updated;
                            sync_start_at(&handle, start_at)
                                .await
                                .map_err(std::io::Error::other)?;
                        }
                    }
                    AppCommand::ResetToNow => {
                        let updated = Local::now().fixed_offset();
                        save_config(&config_path, &AppConfig { start_at: updated })?;
                        start_at = updated;
                        sync_start_at(&handle, start_at)
                            .await
                            .map_err(std::io::Error::other)?;
                    }
                    AppCommand::ShowTimer => {
                        let _ = show_timer_notification(start_at).await;
                    }
                    AppCommand::Quit => break,
                }
            }
        }
    }

    Ok(())
}

impl SoberTray {
    fn elapsed_seconds(&self) -> i64 {
        let seconds = self
            .now
            .signed_duration_since(self.start_at.with_timezone(&Local))
            .num_seconds();
        seconds.max(0)
    }

    fn elapsed_label(&self) -> String {
        format_elapsed(self.elapsed_seconds())
    }

    fn start_label(&self) -> String {
        format!(
            "Started {}",
            self.start_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S %Z")
        )
    }
}

impl Tray for SoberTray {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn title(&self) -> String {
        APP_TITLE.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![tray_icon().clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: String::new(),
            icon_pixmap: vec![tray_icon().clone()],
            title: format!("Sober for {}", self.elapsed_label()),
            description: self.start_label(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.command_tx.send(AppCommand::ShowTimer);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let edit_tx = self.command_tx.clone();
        let reset_tx = self.command_tx.clone();
        let quit_tx = self.command_tx.clone();

        vec![
            StandardItem {
                label: "Edit start date/time...".into(),
                icon_name: "document-edit".into(),
                activate: Box::new(move |_| {
                    let _ = edit_tx.send(AppCommand::EditStart);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Reset to now".into(),
                icon_name: "view-refresh".into(),
                activate: Box::new(move |_| {
                    let _ = reset_tx.send(AppCommand::ResetToNow);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(move |_| {
                    let _ = quit_tx.send(AppCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn tray_icon() -> &'static ksni::Icon {
    static ICON: LazyLock<ksni::Icon> = LazyLock::new(|| {
        let image = image::load_from_memory_with_format(
            include_bytes!("../assets/sober-tray.png"),
            image::ImageFormat::Png,
        )
        .expect("valid tray icon PNG");
        let (width, height) = image.dimensions();
        let mut data = image.into_rgba8().into_vec();
        for pixel in data.chunks_exact_mut(4) {
            pixel.rotate_right(1);
        }
        ksni::Icon {
            width: width as i32,
            height: height as i32,
            data,
        }
    });

    &ICON
}

async fn edit_start_at(
    current_start_at: DateTime<FixedOffset>,
) -> Result<Option<DateTime<FixedOffset>>, String> {
    let mut current_input = current_start_at
        .with_timezone(&Local)
        .format(INPUT_FORMAT)
        .to_string();
    let mut previous_error: Option<String> = None;

    loop {
        let prompt_value = current_input.clone();
        let prompt_error = previous_error.clone();
        let response =
            tokio::task::spawn_blocking(move || prompt_for_start_at(prompt_value, prompt_error))
                .await
                .map_err(|error| error.to_string())??;

        let Some(input) = response else {
            return Ok(None);
        };

        current_input = input.clone();
        match parse_start_at(&input) {
            Ok(start_at) => return Ok(Some(start_at)),
            Err(message) => previous_error = Some(message),
        }
    }
}

fn prompt_for_start_at(
    default_value: String,
    previous_error: Option<String>,
) -> Result<Option<String>, String> {
    let text = match previous_error {
        Some(message) => format!("{message}\n\n{INPUT_HELP_TEXT}"),
        None => INPUT_HELP_TEXT.to_string(),
    };

    let output = Command::new("zenity")
        .arg("--entry")
        .arg("--title")
        .arg(APP_TITLE)
        .arg("--ok-label=Save")
        .arg("--cancel-label=Cancel")
        .arg("--width=520")
        .arg("--text")
        .arg(text)
        .arg("--entry-text")
        .arg(default_value)
        .output()
        .map_err(|error| error.to_string())?;

    match output.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_string())),
        Some(1) => Ok(None),
        Some(code) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let message = if stderr.is_empty() {
                format!("zenity exited with status {code}")
            } else {
                format!("zenity failed: {stderr}")
            };
            Err(message)
        }
        None => Err("zenity terminated unexpectedly".into()),
    }
}

fn parse_start_at(input: &str) -> Result<DateTime<FixedOffset>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Start time cannot be empty.".into());
    }

    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return validate_start_at(parsed);
    }

    if let Ok(date_time) = NaiveDateTime::parse_from_str(trimmed, INPUT_FORMAT) {
        return local_datetime_to_fixed(date_time).and_then(validate_start_at);
    }

    if let Ok(date_time) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M") {
        return local_datetime_to_fixed(date_time).and_then(validate_start_at);
    }

    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let date_time = date.and_time(NaiveTime::MIN);
        return local_datetime_to_fixed(date_time).and_then(validate_start_at);
    }

    Err("Could not parse that time. Use YYYY-MM-DD HH:MM:SS or an RFC3339 timestamp.".into())
}

fn local_datetime_to_fixed(date_time: NaiveDateTime) -> Result<DateTime<FixedOffset>, String> {
    match Local.from_local_datetime(&date_time) {
        LocalResult::Single(value) => Ok(value.fixed_offset()),
        LocalResult::Ambiguous(_, _) => Err(
            "That local time is ambiguous because of daylight saving time. Use an RFC3339 timestamp with an offset instead."
                .into(),
        ),
        LocalResult::None => Err(
            "That local time does not exist in your timezone because of daylight saving time."
                .into(),
        ),
    }
}

fn validate_start_at(start_at: DateTime<FixedOffset>) -> Result<DateTime<FixedOffset>, String> {
    if start_at.with_timezone(&Local) > Local::now() {
        return Err("The sober start time cannot be in the future.".into());
    }

    Ok(start_at)
}

async fn refresh_now(handle: &Handle<SoberTray>) -> Result<(), String> {
    let now = Local::now();
    handle
        .update(move |tray| {
            tray.now = now;
        })
        .await
        .ok_or_else(|| "Tray service is no longer running.".to_string())?;
    Ok(())
}

async fn sync_start_at(
    handle: &Handle<SoberTray>,
    start_at: DateTime<FixedOffset>,
) -> Result<(), String> {
    let now = Local::now();
    handle
        .update(move |tray| {
            tray.start_at = start_at;
            tray.now = now;
        })
        .await
        .ok_or_else(|| "Tray service is no longer running.".to_string())?;
    Ok(())
}

async fn show_timer_notification(start_at: DateTime<FixedOffset>) -> Result<(), String> {
    let title = format!(
        "Sober for {}",
        format_elapsed(elapsed_seconds_for(start_at, Local::now()))
    );
    let body = format!(
        "Started {}",
        start_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S %Z")
    );

    tokio::task::spawn_blocking(move || {
        Command::new("notify-send")
            .arg("-a")
            .arg(APP_TITLE)
            .arg("-i")
            .arg("sober-tray")
            .arg("-t")
            .arg("4500")
            .arg(title)
            .arg(body)
            .status()
            .map_err(|error| error.to_string())
            .and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("notify-send exited with status {status}"))
                }
            })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn config_path() -> Result<PathBuf, Box<dyn Error>> {
    let project_dirs = ProjectDirs::from("", "", APP_ID)
        .ok_or_else(|| "Could not resolve an XDG config directory.".to_string())?;
    Ok(project_dirs.config_dir().join(CONFIG_FILE_NAME))
}

fn load_or_create_config(path: &Path) -> Result<AppConfig, Box<dyn Error>> {
    if path.exists() {
        let contents = fs::read_to_string(path)?;
        return Ok(serde_json::from_str(&contents)?);
    }

    let config = AppConfig {
        start_at: Local::now().fixed_offset(),
    };
    save_config(path, &config)?;
    Ok(config)
}

fn save_config(path: &Path, config: &AppConfig) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let temp_path = path.with_extension("tmp");
    let contents = serde_json::to_string_pretty(config)?;
    fs::write(&temp_path, contents)?;
    fs::rename(temp_path, path)?;
    Ok(())
}

fn format_elapsed(total_seconds: i64) -> String {
    let days = total_seconds / 86_400;
    let hours = (total_seconds % 86_400) / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;

    format!(
        "{} {}, {:02} hours, {:02} minutes, {:02} seconds",
        days,
        if days == 1 { "day" } else { "days" },
        hours,
        minutes,
        seconds
    )
}

fn elapsed_seconds_for(start_at: DateTime<FixedOffset>, now: DateTime<Local>) -> i64 {
    now.signed_duration_since(start_at.with_timezone(&Local))
        .num_seconds()
        .max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_elapsed_time() {
        assert_eq!(
            format_elapsed(93_784),
            "1 day, 02 hours, 03 minutes, 04 seconds"
        );
    }

    #[test]
    fn rejects_future_times() {
        let future = Local::now() + chrono::TimeDelta::hours(1);
        let future = future.fixed_offset();
        assert!(validate_start_at(future).is_err());
    }

    #[test]
    fn parses_rfc3339_input() {
        let parsed = parse_start_at("2024-01-05T13:20:15+01:00").unwrap();
        assert_eq!(parsed.to_rfc3339(), "2024-01-05T13:20:15+01:00");
    }
}
