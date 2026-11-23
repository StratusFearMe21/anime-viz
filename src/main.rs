// Bevy's extracted windows contain deeply nested wgpu synchronization types.
#![recursion_limit = "256"]

#[cfg(feature = "cli")]
use std::path::PathBuf;

use bevy::{
    asset::UnapprovedPathMode,
    ecs::{
        schedule::{
            MultiThreadedExecutor, Schedule, ScheduleLabel, Schedules, SingleThreadedExecutor,
        },
        system::NonSendMarker,
    },
    prelude::*,
    render::{Extract, ExtractSchedule, Render, RenderApp},
    window::{PresentMode, PrimaryWindow, WindowMode},
    winit::{WINIT_WINDOWS, WinitSettings},
};
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass, egui};
#[cfg(feature = "cli")]
use clap::Parser;
#[cfg(any(feature = "processing", feature = "video-export"))]
use clap::Subcommand;
#[cfg(feature = "processing")]
use clap::{Args, error::ErrorKind};
use winit::window::Fullscreen;

mod background;
mod bloom;
mod dancer;
#[cfg(feature = "video-export")]
mod export;
mod midi_playback;
mod note_outline;
mod playback_clock;
mod player;
mod scene_theme;
mod settings;
mod visualizer;

use background::PitchBackgroundPlugin;
use bloom::SceneBloomPlugin;
use dancer::DancerPlugin;
use midi_playback::{MidiNoteEntity, MidiPlaybackPlugin};
use oscili_media::midi;
#[cfg(feature = "processing")]
use oscili_process::cli as processing;
use player::{MusicPlayer, MusicPlayerPlugin};
use scene_theme::SceneThemePlugin;
use settings::{LoadedSettings, SettingsUi, VisualSettings, VisualSettingsPlugin};
use visualizer::VisualizerPlugin;

#[cfg(feature = "cli")]
#[derive(Parser, Debug)]
struct Cli {
    /// Load visual settings from this TOML file (also used by Save settings).
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    #[cfg(any(feature = "processing", feature = "video-export"))]
    #[command(subcommand)]
    command: Option<Command>,
}

#[cfg(any(feature = "processing", feature = "video-export"))]
#[derive(Subcommand, Debug)]
enum Command {
    #[cfg(feature = "processing")]
    /// Run the full processing pipeline or an individual inference command.
    Process(ProcessCommand),
    #[cfg(feature = "video-export")]
    /// Render a song and its MIDI companion to an MP4 with audio.
    Render(export::RenderOptions),
}

#[cfg(feature = "processing")]
#[derive(Args, Debug)]
#[command(version, arg_required_else_help = true, subcommand_negates_reqs = true)]
struct ProcessCommand {
    #[command(subcommand)]
    command: Option<processing::Command>,
    #[command(flatten)]
    pipeline: Option<processing::ProcessArgs>,
}

#[cfg(feature = "processing")]
impl ProcessCommand {
    fn into_command(self) -> clap::error::Result<processing::Command> {
        match (self.command, self.pipeline) {
            (Some(command), None) => Ok(command),
            (None, Some(args)) => Ok(processing::Command::Process(args)),
            (Some(_), Some(_)) => Err(clap::Error::raw(
                ErrorKind::ArgumentConflict,
                "pipeline arguments cannot be combined with a processing subcommand",
            )),
            (None, None) => unreachable!("Clap requires a pipeline song file or subcommand"),
        }
    }
}

#[cfg(feature = "cli")]
fn main() {
    let cli = Cli::parse();
    let settings = match cli
        .config
        .as_deref()
        .map(LoadedSettings::from_file)
        .transpose()
    {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("Configuration failed: {error}");
            std::process::exit(1);
        }
    };

    #[cfg(any(feature = "processing", feature = "video-export"))]
    if let Some(command) = cli.command {
        match command {
            #[cfg(feature = "processing")]
            Command::Process(command) => {
                let command = command.into_command().unwrap_or_else(|error| error.exit());
                if let Err(error) = processing::run(command) {
                    eprintln!("Processing failed: {error:#}");
                    std::process::exit(1);
                }
            }
            #[cfg(feature = "video-export")]
            Command::Render(options) => {
                if let Err(error) = export::render_song(options, settings) {
                    eprintln!("Rendering failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        return;
    }
    visualizer_app_with_settings(settings).run();
}

#[cfg(all(not(feature = "cli"), not(target_arch = "wasm32")))]
fn main() {
    visualizer_app().run();
}

// Trunk loads the module first. The page then calls this export from a click
// handler so Bevy can open its Web Audio output with browser user activation.
#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start_oscili() {
    visualizer_app().run();
}

#[cfg(any(test, not(feature = "cli")))]
fn visualizer_app() -> App {
    visualizer_app_with_settings(None)
}

fn visualizer_app_with_settings(settings: Option<LoadedSettings>) -> App {
    let mut app = App::new();
    if let Some(settings) = settings {
        app.insert_resource(settings);
    }
    app.insert_resource(ClearColor(Color::BLACK))
        // Keep the visualizer smooth on a second monitor while another app has focus.
        .insert_resource(WinitSettings::continuous())
        .add_plugins((
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili".into(),
                        present_mode: PresentMode::AutoVsync,
                        #[cfg(target_arch = "wasm32")]
                        canvas: Some("#oscili".into()),
                        #[cfg(target_arch = "wasm32")]
                        fit_canvas_to_parent: true,
                        ..default()
                    }),
                    ..default()
                })
                .set(AssetPlugin {
                    // Only files explicitly chosen in the picker use a per-load override.
                    unapproved_path_mode: UnapprovedPathMode::Deny,
                    ..default()
                })
                .set(bevy::winit::WinitPlugin {
                    run_on_any_thread: cfg!(test),
                }),
            EguiPlugin::default(),
            VisualSettingsPlugin,
            SceneBloomPlugin,
            MusicPlayerPlugin,
            MidiPlaybackPlugin,
            SceneThemePlugin,
            PitchBackgroundPlugin,
            VisualizerPlugin,
            DancerPlugin,
        ))
        .add_systems(EguiPrimaryContextPass, toolbar.run_if(toolbars_visible));
    #[cfg(not(target_arch = "wasm32"))]
    app.add_systems(Update, exit_fullscreen);
    #[cfg(target_arch = "wasm32")]
    app.add_systems(PostStartup, hide_browser_loading_status);
    configure_frame_schedules(&mut app);
    app
}

#[cfg(target_arch = "wasm32")]
fn hide_browser_loading_status() {
    if let Some(status) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("oscili-status"))
    {
        status.remove();
    }
}

fn configure_frame_schedules(app: &mut App) {
    // This small scene has short, mostly ordered systems. Dispatching each to
    // workers costs more than the parallelism saves. Keep the render thread,
    // audio thread and asynchronous loading pools independent as before.
    app.add_systems(First, apply_main_executor);
    for label in [PreUpdate.intern(), Update.intern(), PostUpdate.intern()] {
        app.edit_schedule(label, |schedule| {
            schedule.set_executor(SingleThreadedExecutor::new());
        });
    }
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        render_app.add_systems(ExtractSchedule, apply_render_executor);
        render_app.edit_schedule(Render, |schedule| {
            set_frame_executor(schedule, render_schedule_parallel(false));
        });
    }
}

/// With pipelined rendering, `Render` runs on the render thread. Only Bevy's
/// multi-threaded executor forwards `NonSendMarker` systems such as macOS
/// `create_surfaces` back to the main thread; a single-threaded executor would
/// touch the `NSView` from the render thread and panic.
fn render_schedule_parallel(parallel: bool) -> bool {
    parallel || cfg!(any(target_os = "macos", target_os = "ios"))
}

fn set_frame_executor(schedule: &mut Schedule, parallel: bool) {
    if parallel && !cfg!(target_arch = "wasm32") {
        schedule.set_executor(MultiThreadedExecutor::new());
    } else {
        schedule.set_executor(SingleThreadedExecutor::new());
    }
}
fn apply_main_executor(world: &mut World, mut previous: Local<bool>) {
    let parallel = world
        .resource::<VisualSettings>()
        .rendering
        .parallel_schedules;
    if *previous == parallel {
        return;
    }
    *previous = parallel;
    let mut schedules = world.resource_mut::<Schedules>();
    for label in [PreUpdate.intern(), Update.intern(), PostUpdate.intern()] {
        if let Some(schedule) = schedules.get_mut(label) {
            set_frame_executor(schedule, parallel);
        }
    }
}
fn apply_render_executor(
    mut schedules: ResMut<Schedules>,
    settings: Extract<Res<VisualSettings>>,
    mut previous: Local<bool>,
) {
    let parallel = render_schedule_parallel(settings.rendering.parallel_schedules);
    if *previous == parallel {
        return;
    }
    *previous = parallel;
    if let Some(schedule) = schedules.get_mut(Render) {
        set_frame_executor(schedule, parallel);
    }
}

fn toolbars_visible(
    windows: Query<(Entity, &Window), With<PrimaryWindow>>,
    _main_thread: NonSendMarker,
) -> bool {
    let Ok((entity, window)) = windows.single() else {
        return false;
    };
    window.mode == WindowMode::Windowed
        // The OS or browser can change fullscreen independently of Bevy's Window mode.
        && WINIT_WINDOWS.with_borrow(|windows| {
            windows
                .get_window(entity)
                .is_none_or(|window| window.fullscreen().is_none())
        })
}

fn set_fullscreen(entity: Entity, mode: Option<Fullscreen>) {
    // Winit can report the actual fullscreen state after an OS or browser exit.
    WINIT_WINDOWS.with_borrow(|windows| {
        if let Some(window) = windows.get_window(entity)
            && window.fullscreen() != mode
        {
            window.set_fullscreen(mode);
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn exit_fullscreen(
    keys: Res<ButtonInput<KeyCode>>,
    windows: Query<Entity, With<PrimaryWindow>>,
    _main_thread: NonSendMarker,
) {
    if keys.just_pressed(KeyCode::Escape)
        && let Ok(entity) = windows.single()
    {
        set_fullscreen(entity, None);
    }
}

fn fullscreen_available() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.document())
            .is_some_and(|document| {
                document.fullscreen_enabled()
                    || js_sys::Reflect::get(&document, &"webkitFullscreenEnabled".into())
                        .is_ok_and(|value| value.as_bool() == Some(true))
            })
    }

    #[cfg(not(target_arch = "wasm32"))]
    true
}

fn fullscreen_button(ui: &mut egui::Ui) -> egui::Response {
    ui.add_enabled_ui(fullscreen_available(), |ui| {
        let response = ui.add(egui::Button::new(()).min_size(egui::vec2(24.0, 0.0)));
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Fullscreen")
        });

        let center = response.rect.center();
        let stroke = egui::Stroke::new(1.5, ui.style().interact(&response).fg_stroke.color);
        for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let corner = center + 6.0 * egui::vec2(x, y);
            ui.painter().line(
                vec![
                    corner - egui::vec2(4.0 * x, 0.0),
                    corner,
                    corner - egui::vec2(0.0, 4.0 * y),
                ],
                stroke,
            );
        }

        response
            .on_hover_text("Enter fullscreen (Esc to exit)")
            .on_disabled_hover_text("Fullscreen is unavailable in this browser")
    })
    .inner
}

fn toolbar(
    mut contexts: EguiContexts,
    mut player: ResMut<MusicPlayer>,
    notes: Query<&MidiNoteEntity>,
    mut settings: SettingsUi,
    windows: Query<Entity, With<PrimaryWindow>>,
    // Creating a native macOS file dialog must happen on the main thread.
    _main_thread: NonSendMarker,
) -> Result {
    let context = contexts.ctx_mut()?;
    let mut viewport = egui::Ui::new(
        context.clone(),
        "viewport".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(context.viewport_rect()),
    );

    egui::Panel::top("toolbar").show(&mut viewport, |ui| {
        let (_, fullscreen) = egui::Sides::new().shrink_left().truncate().show(
            ui,
            |ui| {
                if ui
                    .add_enabled(
                        cfg!(target_arch = "wasm32") || !player.is_busy(),
                        egui::Button::new("Play…"),
                    )
                    .clicked()
                {
                    player.open_song_dialog();
                }
                ui.separator();
                if ui.button("Settings").clicked() {
                    settings.panel.open = !settings.panel.open;
                }
                ui.separator();
                if player.is_busy() {
                    ui.spinner();
                }
                ui.weak(player.status());
            },
            fullscreen_button,
        );
        if fullscreen.clicked()
            && let Ok(entity) = windows.single()
        {
            set_fullscreen(entity, Some(Fullscreen::Borderless(None)));
        }
        if let Some(error) = &player.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    });

    egui::Panel::bottom("playback_status").show(&mut viewport, |ui| {
        ui.horizontal(|ui| {
            if let Some(status) = player.midi_status() {
                ui.small(status);
                ui.separator();
                ui.small(format!("Held notes: {}", notes.iter().count()))
                    .on_hover_ui(|ui| {
                        for held in &notes {
                            ui.label(format!(
                                "Pitch {} / channel {}",
                                held.note.key,
                                held.note.channel + 1
                            ));
                        }
                    });
            }
        });
    });

    // egui takes mutable values even when no control changes. Only notify the
    // rendering systems when the user actually edits a setting.
    settings.show(context, &mut player);
    #[cfg(target_arch = "wasm32")]
    player.show_song_library(context);

    Ok(())
}

#[cfg(all(test, feature = "cli"))]
mod cli_tests {
    use super::*;

    #[test]
    fn config_is_optional_and_available_for_native_launches_and_subcommands() {
        assert!(Cli::try_parse_from(["oscili"]).unwrap().config.is_none());
        for arguments in [
            &["oscili", "--config", "show.toml"][..],
            &["oscili", "--config=show.toml"][..],
            #[cfg(feature = "processing")]
            &["oscili", "--config", "show.toml", "process", "song.wav"][..],
            #[cfg(feature = "video-export")]
            &["oscili", "--config", "show.toml", "render", "song.wav"][..],
            #[cfg(feature = "video-export")]
            &["oscili", "render", "song.wav", "--config", "show.toml"][..],
        ] {
            let cli = Cli::try_parse_from(arguments).unwrap();
            assert_eq!(cli.config, Some(PathBuf::from("show.toml")));
        }
        assert!(Cli::try_parse_from(["oscili", "--config"]).is_err());
    }

    #[test]
    fn subcommands_require_their_features() {
        use clap::CommandFactory;

        assert_eq!(
            Cli::command().find_subcommand("render").is_some(),
            cfg!(feature = "video-export")
        );
        assert_eq!(
            Cli::command().find_subcommand("process").is_some(),
            cfg!(feature = "processing")
        );
    }

    #[cfg(feature = "processing")]
    #[test]
    fn process_accepts_both_full_pipeline_spellings() {
        for mut arguments in [
            vec!["oscili", "process"],
            vec!["oscili", "process", "process"],
        ] {
            arguments.extend(["--models-dir", "models", "song.wav", "--threads", "2"]);
            let cli = Cli::try_parse_from(arguments).unwrap();
            let Some(Command::Process(command)) = cli.command else {
                panic!("expected the processing command");
            };
            let processing::Command::Process(args) = command.into_command().unwrap() else {
                panic!("expected the full pipeline");
            };
            assert_eq!(args.file, PathBuf::from("song.wav"));
            assert_eq!(args.models_dir, PathBuf::from("models"));
            assert_eq!(args.threads.unwrap().get(), 2);
        }
    }

    #[cfg(feature = "processing")]
    #[test]
    fn process_accepts_global_config_before_a_nested_command() {
        let cli = Cli::try_parse_from([
            "oscili",
            "process",
            "--config",
            "show.toml",
            "beats",
            "song.wav",
            "--model",
            "beats.onnx",
            "--logits",
        ])
        .unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("show.toml")));
        let Some(Command::Process(command)) = cli.command else {
            panic!("expected the processing command");
        };
        let processing::Command::Beats(args) = command.into_command().unwrap() else {
            panic!("expected beat tracking");
        };
        assert_eq!(args.input, PathBuf::from("song.wav"));
        assert_eq!(args.model, PathBuf::from("beats.onnx"));
        assert!(args.logits);
    }

    #[cfg(feature = "processing")]
    #[test]
    fn process_rejects_a_pipeline_file_with_a_nested_command() {
        let cli = Cli::try_parse_from([
            "oscili",
            "process",
            "pipeline.wav",
            "beats",
            "song.wav",
            "--model",
            "beats.onnx",
        ])
        .unwrap();
        let Some(Command::Process(command)) = cli.command else {
            panic!("expected the processing command");
        };
        assert_eq!(
            command.into_command().unwrap_err().kind(),
            ErrorKind::ArgumentConflict
        );
    }
}
