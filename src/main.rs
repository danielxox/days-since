use chrono::{
    DateTime, FixedOffset, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone,
};
use directories::ProjectDirs;
use glib::translate::ToGlibPtr;
use gtk::gdk;
use gtk::gdk_pixbuf::PixbufLoader;
use gtk::prelude::*;
use gtk::{Box as GtkBox, Button, Label, Orientation, Window, WindowPosition, WindowType, glib};
use image::GenericImageView;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Handle, Status, ToolTip, Tray, TrayMethods};
use serde::{Deserialize, Serialize};
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::LazyLock;
use tokio::sync::mpsc;
use tokio::time::{self, Duration, MissedTickBehavior};

const APP_ID: &str = "days-since";
const APP_TITLE: &str = "Days Since";
const LEGACY_APP_ID: &str = "sober-tray";
const CONFIG_FILE_NAME: &str = "config.json";
const DEFAULT_SUBJECT: &str = "alcohol";
const INPUT_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const POPUP_ROLE: &str = "popup";
const START_AT_HELP_TEXT: &str = "Enter when you stopped in local time.

Accepted formats:
- YYYY-MM-DD
- YYYY-MM-DD HH:MM
- YYYY-MM-DD HH:MM:SS
- RFC3339 with offset";
const SUBJECT_HELP_TEXT: &str = "What did you stop?

Examples:
- alcohol
- porn
- doom scrolling
- fast food
- soda";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AppConfig {
    #[serde(default = "default_subject")]
    subject: String,
    start_at: DateTime<FixedOffset>,
}

#[derive(Clone)]
struct DaysSinceTray {
    command_tx: mpsc::UnboundedSender<AppCommand>,
    now: DateTime<Local>,
    subject: String,
    start_at: DateTime<FixedOffset>,
}

#[derive(Clone, Copy, Debug)]
enum AppCommand {
    EditStart,
    EditSubject,
    Quit,
    ResetToNow,
    ShowPopup { x: i32, y: i32 },
}

#[derive(Debug)]
struct PopupArgs {
    subject: String,
    start_at: DateTime<FixedOffset>,
    _x: i32,
    _y: i32,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn Error>> {
    set_process_identity();

    if let Some(args) = popup_args_from_env()? {
        return run_popup(args);
    }

    let config_path = config_path()?;
    let mut config = load_or_create_config(&config_path)?;
    let mut popup_process = None;

    let (command_tx, mut command_rx) = mpsc::unbounded_channel();
    let tray = DaysSinceTray {
        command_tx,
        now: Local::now(),
        subject: config.subject.clone(),
        start_at: config.start_at,
    };

    let handle = tray.assume_sni_available(true).spawn().await?;
    let mut ticker = time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                reap_popup_process(&mut popup_process);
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
                        close_popup_process(&mut popup_process);
                        if let Some(updated) =
                            edit_start_at(config.start_at).await.map_err(std::io::Error::other)?
                        {
                            config.start_at = updated;
                            save_config(&config_path, &config)?;
                            sync_config(&handle, &config)
                                .await
                                .map_err(std::io::Error::other)?;
                        }
                    }
                    AppCommand::EditSubject => {
                        close_popup_process(&mut popup_process);
                        if let Some(updated) =
                            edit_subject(&config.subject).await.map_err(std::io::Error::other)?
                        {
                            config.subject = updated;
                            save_config(&config_path, &config)?;
                            sync_config(&handle, &config)
                                .await
                                .map_err(std::io::Error::other)?;
                        }
                    }
                    AppCommand::ResetToNow => {
                        let updated = Local::now().fixed_offset();
                        close_popup_process(&mut popup_process);
                        config.start_at = updated;
                        save_config(&config_path, &config)?;
                        sync_config(&handle, &config)
                            .await
                            .map_err(std::io::Error::other)?;
                    }
                    AppCommand::ShowPopup { x, y } => {
                        spawn_popup_process(&mut popup_process, &config, x, y)?;
                    }
                    AppCommand::Quit => {
                        close_popup_process(&mut popup_process);
                        break;
                    }
                }
            }
        }
    }

    close_popup_process(&mut popup_process);
    Ok(())
}

impl DaysSinceTray {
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

    fn heading(&self) -> String {
        format!("Days since {}", self.subject)
    }

    fn started_label(&self) -> String {
        format!(
            "Started {}",
            self.start_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S %Z")
        )
    }
}

impl Tray for DaysSinceTray {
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
        self.heading()
    }

    fn icon_name(&self) -> String {
        APP_ID.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![tray_icon().clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: APP_ID.into(),
            icon_pixmap: vec![tray_icon().clone()],
            title: self.heading(),
            description: format!("{}\n{}", self.elapsed_label(), self.started_label()),
        }
    }

    fn activate(&mut self, x: i32, y: i32) {
        let _ = self.command_tx.send(AppCommand::ShowPopup { x, y });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let subject_tx = self.command_tx.clone();
        let edit_tx = self.command_tx.clone();
        let reset_tx = self.command_tx.clone();
        let quit_tx = self.command_tx.clone();

        vec![
            StandardItem {
                label: "Edit tracked thing...".into(),
                icon_name: "document-edit".into(),
                activate: Box::new(move |_| {
                    let _ = subject_tx.send(AppCommand::EditSubject);
                }),
                ..Default::default()
            }
            .into(),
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
            include_bytes!("../assets/days-since.png"),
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

fn app_icon_png_bytes() -> &'static [u8] {
    include_bytes!("../assets/days-since.png")
}

fn set_process_identity() {
    gtk::glib::set_prgname(Some(APP_ID));
    glib::set_application_name(APP_TITLE);
}

fn apply_gtk_app_identity(window: Option<&Window>) -> Result<(), Box<dyn Error>> {
    set_process_identity();
    Window::set_default_icon_name(APP_ID);

    let loader = PixbufLoader::new();
    loader.write(app_icon_png_bytes())?;
    loader.close()?;

    let icon = loader
        .pixbuf()
        .ok_or_else(|| "Could not load the app icon.".to_string())?;
    Window::set_default_icon(&icon);

    if let Some(window) = window {
        window.set_icon(Some(&icon));
        window.set_icon_name(Some(APP_ID));
        window.set_role(POPUP_ROLE);
        unsafe {
            gtk::ffi::gtk_window_set_wmclass(
                window.to_glib_none().0,
                APP_ID.to_glib_none().0,
                APP_ID.to_glib_none().0,
            );
        }
    }

    Ok(())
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

async fn edit_subject(current_subject: &str) -> Result<Option<String>, String> {
    let mut current_input = current_subject.to_string();
    let mut previous_error: Option<String> = None;

    loop {
        let prompt_value = current_input.clone();
        let prompt_error = previous_error.clone();
        let response =
            tokio::task::spawn_blocking(move || prompt_for_subject(prompt_value, prompt_error))
                .await
                .map_err(|error| error.to_string())??;

        let Some(input) = response else {
            return Ok(None);
        };

        current_input = input.clone();
        match normalize_subject(&input) {
            Ok(subject) => return Ok(Some(subject)),
            Err(message) => previous_error = Some(message),
        }
    }
}

fn prompt_for_start_at(
    default_value: String,
    previous_error: Option<String>,
) -> Result<Option<String>, String> {
    let text = match previous_error {
        Some(message) => format!("{message}\n\n{START_AT_HELP_TEXT}"),
        None => START_AT_HELP_TEXT.to_string(),
    };

    let output = Command::new("zenity")
        .arg("--entry")
        .arg("--title")
        .arg(APP_TITLE)
        .arg("--icon")
        .arg(APP_ID)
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

fn prompt_for_subject(
    default_value: String,
    previous_error: Option<String>,
) -> Result<Option<String>, String> {
    let text = match previous_error {
        Some(message) => format!("{message}\n\n{SUBJECT_HELP_TEXT}"),
        None => SUBJECT_HELP_TEXT.to_string(),
    };

    let output = Command::new("zenity")
        .arg("--entry")
        .arg("--title")
        .arg(APP_TITLE)
        .arg("--icon")
        .arg(APP_ID)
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

fn normalize_subject(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("The tracked thing cannot be empty.".into());
    }

    Ok(trimmed.to_string())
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
        return Err("The start time cannot be in the future.".into());
    }

    Ok(start_at)
}

async fn refresh_now(handle: &Handle<DaysSinceTray>) -> Result<(), String> {
    let now = Local::now();
    handle
        .update(move |tray| {
            tray.now = now;
        })
        .await
        .ok_or_else(|| "Tray service is no longer running.".to_string())?;
    Ok(())
}

async fn sync_config(handle: &Handle<DaysSinceTray>, config: &AppConfig) -> Result<(), String> {
    let now = Local::now();
    let subject = config.subject.clone();
    let start_at = config.start_at;
    handle
        .update(move |tray| {
            tray.subject = subject;
            tray.start_at = start_at;
            tray.now = now;
        })
        .await
        .ok_or_else(|| "Tray service is no longer running.".to_string())?;
    Ok(())
}

fn config_path() -> Result<PathBuf, Box<dyn Error>> {
    let project_dirs = ProjectDirs::from("", "", APP_ID)
        .ok_or_else(|| "Could not resolve an XDG config directory.".to_string())?;
    Ok(project_dirs.config_dir().join(CONFIG_FILE_NAME))
}

fn legacy_config_path() -> Result<Option<PathBuf>, Box<dyn Error>> {
    let Some(project_dirs) = ProjectDirs::from("", "", LEGACY_APP_ID) else {
        return Ok(None);
    };
    Ok(Some(project_dirs.config_dir().join(CONFIG_FILE_NAME)))
}

fn load_or_create_config(path: &Path) -> Result<AppConfig, Box<dyn Error>> {
    if path.exists() {
        return load_config(path);
    }

    if let Some(legacy_path) = legacy_config_path()? {
        if legacy_path.exists() {
            let config = load_config(&legacy_path)?;
            save_config(path, &config)?;
            return Ok(config);
        }
    }

    let config = AppConfig {
        subject: default_subject(),
        start_at: Local::now().fixed_offset(),
    };
    save_config(path, &config)?;
    Ok(config)
}

fn load_config(path: &Path) -> Result<AppConfig, Box<dyn Error>> {
    let contents = fs::read_to_string(path)?;
    let mut config: AppConfig = serde_json::from_str(&contents)?;
    config.subject = normalize_subject(&config.subject).unwrap_or_else(|_| default_subject());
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

fn default_subject() -> String {
    DEFAULT_SUBJECT.into()
}

fn popup_heading(subject: &str) -> String {
    format!("Days since {subject}")
}

fn format_started_label(start_at: DateTime<FixedOffset>) -> String {
    format!(
        "Started {}",
        start_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S %Z")
    )
}

fn popup_args_from_env() -> Result<Option<PopupArgs>, Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(first_arg) = args.next() else {
        return Ok(None);
    };
    if first_arg != "--popup" {
        return Ok(None);
    }

    let mut subject = None;
    let mut start_at = None;
    let mut x = None;
    let mut y = None;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--subject" => subject = args.next(),
            "--start-at" => {
                let value = args.next().ok_or("Missing value for --start-at")?;
                start_at = Some(DateTime::parse_from_rfc3339(&value)?);
            }
            "--x" => {
                let value = args.next().ok_or("Missing value for --x")?;
                x = Some(value.parse()?);
            }
            "--y" => {
                let value = args.next().ok_or("Missing value for --y")?;
                y = Some(value.parse()?);
            }
            other => return Err(format!("Unknown argument: {other}").into()),
        }
    }

    let subject = normalize_subject(&subject.ok_or("Missing value for --subject")?)
        .map_err(std::io::Error::other)?;

    Ok(Some(PopupArgs {
        subject,
        start_at: start_at.ok_or("Missing value for --start-at")?,
        _x: x.ok_or("Missing value for --x")?,
        _y: y.ok_or("Missing value for --y")?,
    }))
}

fn spawn_popup_process(
    popup_process: &mut Option<Child>,
    config: &AppConfig,
    x: i32,
    y: i32,
) -> Result<(), Box<dyn Error>> {
    close_popup_process(popup_process);
    *popup_process = Some(
        Command::new(env::current_exe()?)
            .arg("--popup")
            .arg("--subject")
            .arg(&config.subject)
            .arg("--start-at")
            .arg(config.start_at.to_rfc3339())
            .arg("--x")
            .arg(x.to_string())
            .arg("--y")
            .arg(y.to_string())
            .spawn()?,
    );
    Ok(())
}

fn close_popup_process(popup_process: &mut Option<Child>) {
    let Some(child) = popup_process.as_mut() else {
        return;
    };

    match child.try_wait() {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(_) => {}
    }

    *popup_process = None;
}

fn reap_popup_process(popup_process: &mut Option<Child>) {
    let should_clear = match popup_process.as_mut() {
        Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
        None => false,
    };

    if should_clear {
        *popup_process = None;
    }
}

fn run_popup(args: PopupArgs) -> Result<(), Box<dyn Error>> {
    gtk::init()?;

    let window = Window::new(WindowType::Toplevel);
    apply_gtk_app_identity(Some(&window))?;
    window.set_title(APP_TITLE);
    window.set_position(WindowPosition::CenterAlways);
    window.set_decorated(true);
    window.set_resizable(false);
    window.set_keep_above(true);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_border_width(14);

    let container = GtkBox::new(Orientation::Vertical, 8);

    let title_label = Label::new(Some(&popup_heading(&args.subject)));
    title_label.set_xalign(0.0);
    title_label.set_line_wrap(true);

    let elapsed_label = Label::new(None);
    elapsed_label.set_xalign(0.0);
    elapsed_label.set_line_wrap(true);

    let started_label = Label::new(Some(&format_started_label(args.start_at)));
    started_label.set_xalign(0.0);
    started_label.set_line_wrap(true);

    let close_button = Button::with_label("Close");

    container.add(&title_label);
    container.add(&elapsed_label);
    container.add(&started_label);
    container.add(&close_button);
    window.add(&container);

    update_popup_labels(&elapsed_label, &started_label, args.start_at);

    let elapsed_label_for_timer = elapsed_label.clone();
    let started_label_for_timer = started_label.clone();
    let start_at = args.start_at;
    glib::timeout_add_seconds_local(1, move || {
        update_popup_labels(&elapsed_label_for_timer, &started_label_for_timer, start_at);
        glib::ControlFlow::Continue
    });

    let window_for_button = window.clone();
    close_button.connect_clicked(move |_| {
        window_for_button.close();
    });
    window.connect_hide(|_| {
        gtk::main_quit();
    });
    window.connect_delete_event(|_, _| glib::Propagation::Proceed);
    window.connect_key_press_event(|window, event| {
        if event.keyval() == gdk::keys::constants::Escape {
            window.close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });

    window.show_all();
    window.present();

    gtk::main();
    Ok(())
}

fn update_popup_labels(
    elapsed_label: &Label,
    started_label: &Label,
    start_at: DateTime<FixedOffset>,
) {
    elapsed_label.set_text(&format_elapsed(elapsed_seconds_for(start_at, Local::now())));
    started_label.set_text(&format_started_label(start_at));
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
    fn rejects_empty_subjects() {
        assert!(normalize_subject("   ").is_err());
    }

    #[test]
    fn parses_rfc3339_input() {
        let parsed = parse_start_at("2024-01-05T13:20:15+01:00").unwrap();
        assert_eq!(parsed.to_rfc3339(), "2024-01-05T13:20:15+01:00");
    }
}
