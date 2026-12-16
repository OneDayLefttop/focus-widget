// Release builds must not open a console window next to the widget. Debug
// builds keep the console so `cargo run` still shows env_logger output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use focus_widget::app::{AppEnv, AppState, AppStateGlobal};
use focus_widget::platform;
use focus_widget::ui::text_input;

use gpui::{App, AppContext};

fn main() {
    env_logger::init();

    // Only one resident timer process per Windows session.
    let Some(_single_instance) = platform::acquire_single_instance() else {
        eprintln!("Focus Widget 已在运行。");
        return;
    };

    gpui_platform::application().run(|cx: &mut App| {
        cx.bind_keys(text_input::bindings());

        let env = AppEnv::system();
        let state = cx.new(|cx| AppState::new(cx, env));
        cx.set_global(AppStateGlobal(state.clone()));
        state.update(cx, |app, cx| app.start(cx));
        cx.activate(true);
    });
}
