// Bevy's extracted windows contain deeply nested wgpu synchronization types.
#![recursion_limit = "256"]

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
use clap::{Args, Parser, Subcommand, error::ErrorKind};

mod audio_decode;
mod background;
mod bloom;
mod dancer;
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
use oscili_process::{cli as processing, midi};
use player::{MusicPlayer, MusicPlayerPlugin};
use scene_theme::SceneThemePlugin;
use settings::{LoadedSettings, SettingsUi, VisualSettings, VisualSettingsPlugin};
use visualizer::VisualizerPlugin;

#[derive(Parser, Debug)]
struct Cli {
    /// Load visual settings from this TOML file (also used by Save settings).
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the full processing pipeline or an individual inference command.
    Process(ProcessCommand),
    /// Render a song and its MIDI companion to an MP4 with audio.
    Render(export::RenderOptions),
}

#[derive(Args, Debug)]
#[command(version, arg_required_else_help = true, subcommand_negates_reqs = true)]
struct ProcessCommand {
    #[command(subcommand)]
    command: Option<processing::Command>,
    #[command(flatten)]
    pipeline: Option<processing::ProcessArgs>,
}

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

    match cli.command {
        Some(Command::Process(command)) => {
            let command = command.into_command().unwrap_or_else(|error| error.exit());
            if let Err(error) = processing::run(command) {
                eprintln!("Processing failed: {error:#}");
                std::process::exit(1);
            }
        }
        Some(Command::Render(options)) => {
            if let Err(error) = export::render_song(options, settings) {
                eprintln!("Rendering failed: {error}");
                std::process::exit(1);
            }
        }
        None => {
            visualizer_app_with_settings(settings).run();
        }
    }
}

#[cfg(test)]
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
    configure_frame_schedules(&mut app);
    app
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
    if parallel {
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
        // The window manager can enter fullscreen without changing Bevy's Window mode.
        && WINIT_WINDOWS.with_borrow(|windows| {
            windows
                .get_window(entity)
                .is_none_or(|window| window.fullscreen().is_none())
        })
}

fn toolbar(
    mut contexts: EguiContexts,
    mut player: ResMut<MusicPlayer>,
    notes: Query<&MidiNoteEntity>,
    mut settings: SettingsUi,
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
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui
                    .add_enabled(!player.is_busy(), egui::Button::new("Play…"))
                    .clicked()
                {
                    player.open_song_dialog();
                    ui.close();
                }
            });
            ui.separator();
            if ui.button("Settings").clicked() {
                settings.panel.open = !settings.panel.open;
            }
            ui.separator();
            if player.is_busy() {
                ui.spinner();
            }
            ui.weak(player.status());
        });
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

    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn config_is_optional_and_available_for_native_launches_and_subcommands() {
        assert!(Cli::try_parse_from(["oscili"]).unwrap().config.is_none());
        for arguments in [
            vec!["oscili", "--config", "show.toml"],
            vec!["oscili", "--config", "show.toml", "render", "song.wav"],
            vec!["oscili", "render", "song.wav", "--config", "show.toml"],
        ] {
            let cli = Cli::try_parse_from(arguments).unwrap();
            assert_eq!(cli.config, Some(PathBuf::from("show.toml")));
        }
        assert!(Cli::try_parse_from(["oscili", "--config"]).is_err());
    }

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
