//! What Android needs that a computer does not: the way in, the app's own
//! folder, and leave to read and write the user's files.

use android_activity::AndroidApp;
use eframe::egui;
use jni::objects::{JObject, JValue};
use jni::{jni_sig, jni_str};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The same as `package` in packaging/android/AndroidManifest.xml.
const PACKAGE: &str = "io.github.krickatthedisco.amber";

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// Android calls this on a thread of its own when Amber is opened.
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let _ = APP.set(app);
    // The person's own printers join the catalog before anything looks one up.
    crate::own::startup();
    if let Err(err) = crate::app::run(Vec::new()) {
        eprintln!("Amber: {err}");
    }
    // The window's event loop can be made once in a process, so the next
    // opening needs a new one.
    std::process::exit(0);
}

pub fn app() -> Option<AndroidApp> {
    APP.get().cloned()
}

/// The folder only Amber can see, kept until the app is removed.
pub fn data_dir() -> Option<PathBuf> {
    APP.get()?.internal_data_path()
}

fn with_activity<T>(
    work: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>,
) -> Option<T> {
    let app = APP.get()?;
    // SAFETY: android-activity hands out this process's own Java machine.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let done = vm.attach_current_thread(|env| {
        // SAFETY: a global reference to the activity, which android-activity
        // keeps while the app runs. JObject does not free it.
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        work(env, &activity)
    });
    match done {
        Ok(value) => Some(value),
        Err(err) => {
            eprintln!("Amber: Android refused: {err}");
            None
        }
    }
}

/// Whether the user has let Amber reach files outside its own folder.
pub fn all_files_allowed() -> bool {
    with_activity(|env, _| {
        env.call_static_method(
            jni_str!("android/os/Environment"),
            jni_str!("isExternalStorageManager"),
            jni_sig!("()Z"),
            &[],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// Opens the page of Android's settings where that is turned on.
pub fn ask_for_all_files() {
    with_activity(|env, activity| {
        let action = env.new_string("android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION")?;
        let package = env.new_string(format!("package:{PACKAGE}"))?;
        let uri = env
            .call_static_method(
                jni_str!("android/net/Uri"),
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[JValue::Object(&package)],
            )?
            .l()?;
        let intent = env.new_object(
            jni_str!("android/content/Intent"),
            jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;
        env.call_method(
            activity,
            jni_str!("startActivity"),
            jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    });
}

/// Keeps the window clear of the system's bars and the keyboard, and lets
/// the Back button do what Esc does.
pub fn fit_input(ctx: &egui::Context, raw: &mut egui::RawInput) {
    for event in &mut raw.events {
        if let egui::Event::Key { key, .. } = event
            && *key == egui::Key::BrowserBack
        {
            *key = egui::Key::Escape;
        }
    }
    let (Some(app), Some(screen)) = (APP.get(), raw.screen_rect) else {
        return;
    };
    let clear = app.content_rect();
    if clear.right <= clear.left || clear.bottom <= clear.top {
        return;
    }
    let points = |pixels: i32| pixels as f32 / ctx.pixels_per_point();
    let edge = |gap: f32| gap.max(0.0);
    raw.safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
        left: edge(points(clear.left)),
        right: edge(screen.width() - points(clear.right)),
        top: edge(points(clear.top)),
        bottom: edge(screen.height() - points(clear.bottom)),
    }));
}
