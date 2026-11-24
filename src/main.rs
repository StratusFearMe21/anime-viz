// Bevy's extracted windows contain deeply nested wgpu synchronization types.
#![recursion_limit = "256"]

extern crate alloc;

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
use bevy_egui::{EguiPlugin, EguiPrimaryContextPass};
use clap::{Parser, Subcommand};

mod audio_decode;
mod background;
mod bloom;
mod dancer;
mod export;
mod midi;
mod midi_playback;
mod mu_twin;
mod note_outline;
mod playback_clock;
mod player;
mod process;
mod scene_theme;
mod settings;
mod song_library;
mod stem_loudness;
mod studio_ui;
use studio_ui::toolbar;
mod visualizer;

use background::PitchBackgroundPlugin;
use bloom::SceneBloomPlugin;
use dancer::DancerPlugin;
use midi_playback::MidiPlaybackPlugin;
use mu_twin::MuTwinPlugin;
use player::MusicPlayerPlugin;
use scene_theme::SceneThemePlugin;
use settings::{LoadedSettings, VisualSettings, VisualSettingsPlugin};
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
    /// Open synchronized Mu twin previews for a prepared comparison song.
    Compare {
        file: PathBuf,
        /// Start in Smart Mix using the saved source selection.
        #[arg(long)]
        smart_mix: bool,
        /// Songs to play next, in this order.
        #[arg(long, num_args=1.., value_name="FILE")]
        queue: Vec<PathBuf>,
        /// Start the shared transport at this source-song time in seconds.
        #[arg(long, value_parser = song_position)]
        at: Option<f64>,
    },
    Process {
        file: PathBuf,
    },
    /// Render a song and its MIDI companion to an MP4 with audio.
    Render(export::RenderOptions),
}

fn song_position(value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|t| t.is_finite() && *t >= 0.)
        .ok_or_else(|| "Expected a finite, nonnegative source time in seconds".into())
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
        Some(Command::Compare {
            file,
            at,
            smart_mix,
            queue,
        }) => {
            let queue = queue
                .iter()
                .map(|p| {
                    p.canonicalize().unwrap_or_else(|e| {
                        eprintln!("Cannot queue {}: {e}", p.display());
                        std::process::exit(1);
                    })
                })
                .collect::<Vec<_>>();
            let path = file.canonicalize().unwrap_or_else(|err| {
                eprintln!("Cannot open {}: {err}", file.display());
                std::process::exit(1);
            });
            visualizer_app_with_settings(settings)
                .add_systems(
                    Startup,
                    move |mut player: ResMut<player::MusicPlayer>,
                          mut studio: ResMut<mu_twin::comparison::Studio>,
                          mut values: ResMut<VisualSettings>,
                          server: Res<AssetServer>| {
                        values.background.scene = settings::SceneStyle::MuTwin;
                        studio.preview = if smart_mix {
                            mu_twin::comparison::Preview::Smart
                        } else {
                            mu_twin::comparison::Preview::Compare
                        };
                        player.queue.extend(queue.iter().cloned());
                        player.load_song_at(path.clone(), &server, at);
                    },
                )
                .run();
        }
        Some(Command::Process { file }) => {
            if let Err(error) = process::process_song(&file) {
                eprintln!("Processing failed: {error}");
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
        .insert_resource(mu_twin::comparison::Studio::native())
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
                    // Only explicitly selected songs use a per-load override.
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
            MuTwinPlugin,
        ))
        .init_resource::<studio_ui::Sidebar>()
        .add_systems(
            EguiPrimaryContextPass,
            (toolbars_visible.pipe(studio_ui::window_mode), toolbar).chain(),
        );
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
}
