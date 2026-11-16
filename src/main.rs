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
use bevy_seedling::SeedlingPlugins;
use clap::{Parser, Subcommand};

mod background;
mod bloom;
mod dancer;
mod midi;
mod midi_playback;
mod player;
mod process;
mod scene_theme;
mod settings;
mod stem_loudness;
mod visualizer;

use background::PitchBackgroundPlugin;
use bloom::SceneBloomPlugin;
use dancer::DancerPlugin;
use midi_playback::{MidiNoteEntity, MidiPlayback, MidiPlaybackPlugin};
use player::{MusicPlayer, MusicPlayerPlugin};
use scene_theme::SceneThemePlugin;
use settings::{SettingsUi, VisualSettings, VisualSettingsPlugin};
use visualizer::VisualizerPlugin;

#[derive(Parser, Debug)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    Process { file: PathBuf },
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Process { file }) => {
            if let Err(error) = process::process_song(&file) {
                eprintln!("Processing failed: {error}");
                std::process::exit(1);
            }
        }
        None => {
            visualizer_app().run();
        }
    }
}

fn visualizer_app() -> App {
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::BLACK))
        // Keep the visualizer smooth on a second monitor while another app has focus.
        .insert_resource(WinitSettings::continuous())
        .add_plugins((
            DefaultPlugins
                // All artwork uses Camera2d. Keep the requested Cargo features,
                // but skip unused 3D lighting, shadows and material systems.
                .build()
                .disable::<bevy::pbr::PbrPlugin>()
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili".into(),
                        present_mode: PresentMode::AutoNoVsync,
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
            SeedlingPlugins,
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
            schedule.set_executor(SingleThreadedExecutor::new());
        });
    }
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
    let parallel = settings.rendering.parallel_schedules;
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
    mut playbacks: Query<&mut MidiPlayback>,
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
            let mut full_outline = settings.values.dancer.full_outline;
            if ui.checkbox(&mut full_outline, "Full outline").changed() {
                settings.values.dancer.full_outline = full_outline;
            }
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
                if let Some((mut bpm, source)) = player.tempo() {
                    ui.separator();
                    ui.small("BPM");
                    if ui.add(egui::DragValue::new(&mut bpm)
                        .speed(0.1).range(20.0..=400.0).max_decimals(1))
                        .on_hover_text("Read from the companion MIDI; tempos at or below 100 BPM are doubled for visuals. Adjust to control triangle travel time and dance speed. Note timestamps stay unchanged.")
                        .changed() {
                        player.set_visual_bpm(bpm);
                        if let Some(song) = player.song_entity()
                            && let Ok(mut playback) = playbacks.get_mut(song) {
                            playback.set_visual_bpm(bpm);
                        }
                    }
                    ui.small(source);
                }
            }
        });
    });

    // egui takes mutable values even when no control changes. Only notify the
    // rendering systems when the user actually edits a setting.
    settings.show(context);

    Ok(())
}
