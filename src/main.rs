use std::collections::VecDeque;
use std::fs;
use std::path::Path;

use bevy::app::AppExit;
use bevy::core_pipeline::fullscreen_material::{FullscreenMaterial, FullscreenMaterialPlugin};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::core_pipeline::{Core2d, Core2dSystems};
use bevy::ecs::schedule::{IntoScheduleConfigs, ScheduleConfigs, ScheduleLabel};
use bevy::ecs::system::BoxedSystem;
use bevy::prelude::*;
use bevy::render::RenderApp;
use bevy::render::extract_component::ExtractComponent;
use bevy::render::render_resource::ShaderType;
use bevy::render::view::screenshot::{Screenshot, save_to_disk};
use bevy::shader::ShaderRef;
use bevy::window::WindowResolution;

/// 传给 WESL 全屏后处理着色器的 Uniform 参数。
#[derive(Component, ExtractComponent, Clone, Copy, ShaderType)]
#[extract_app(RenderApp)]
struct FlashGuardSettings {
    /// 0.0 = 完全放行，1.0 = 最大防频闪保护
    attenuation: f32,
    /// 保护全开时的目标相对亮度软上限（WCAG 线性亮度空间）
    max_luminance: f32,
    /// 饱和红闪压制强度（0.0..1.0）
    red_suppression: f32,
    /// 分屏对比线归一化 X：0.5 为左原图右滤波，<=0.0 全屏开启，>=1.0 全屏关闭
    split_x: f32,
}

impl Default for FlashGuardSettings {
    fn default() -> Self {
        Self {
            attenuation: 0.0,
            max_luminance: 0.24,
            red_suppression: 0.85,
            split_x: 0.5,
        }
    }
}

impl FullscreenMaterial for FlashGuardSettings {
    fn fragment_shader() -> ShaderRef {
        "shaders/flash_guard.wesl".into()
    }

    fn schedule() -> impl ScheduleLabel + Clone {
        Core2d
    }

    fn schedule_configs(system: ScheduleConfigs<BoxedSystem>) -> ScheduleConfigs<BoxedSystem> {
        system
            .in_set(Core2dSystems::PostProcess)
            .after(tonemapping)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DemoMode {
    SingleBurst,
    ChainOverload,
}

#[derive(Resource)]
struct DemoConfig {
    capture_mode: bool,
    mode: DemoMode,
    split_enabled: bool,
    guard_enabled: bool,
    sim_time: f32,
    frame: u32,
    chain_timer: f32,
    rng_state: u64,
    captured_single: bool,
    captured_chain: bool,
    csv_written: bool,
}

impl DemoConfig {
    fn new(capture_mode: bool) -> Self {
        Self {
            capture_mode,
            mode: if capture_mode {
                DemoMode::SingleBurst
            } else {
                DemoMode::ChainOverload
            },
            split_enabled: true,
            guard_enabled: true,
            sim_time: 0.0,
            frame: 0,
            chain_timer: 0.0,
            rng_state: 0x5EED_2026_1214,
            captured_single: false,
            captured_chain: false,
            csv_written: false,
        }
    }

    fn next_f32(&mut self) -> f32 {
        self.rng_state = self
            .rng_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let bits = (self.rng_state >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }
}

#[derive(Component)]
struct ExplosionLayer {
    age: f32,
    lifetime: f32,
    start_radius: f32,
    end_radius: f32,
    base_color: LinearRgba,
    /// 对屏幕预估亮度的权重贡献（核心闪光权重高，外环权重低）
    luminance_weight: f32,
}

#[derive(Component)]
struct SparkParticle {
    velocity: Vec2,
    age: f32,
    lifetime: f32,
    base_color: LinearRgba,
}

#[derive(Component)]
struct StatusHudText;

#[derive(Component)]
struct SplitLabelRaw;

#[derive(Component)]
struct SplitLabelFiltered;

struct LuminanceSample {
    time: f32,
    raw_lum: f32,
    filtered_lum: f32,
    flashes_1s: usize,
    attenuation: f32,
}

#[derive(Resource, Default)]
struct FlashGuardState {
    /// 最近 1 秒内的显著上升沿闪光时间戳
    flash_events: VecDeque<f32>,
    /// 上一帧预估相对亮度（用于检测 ΔL >= 0.10 的突变上升沿）
    prev_lum: f32,
    /// 上一次记录闪光的时间，避免同一波峰连续重复计数
    last_flash_mark: f32,
    /// 平滑后的当前压制系数（快攻慢放）
    attenuation: f32,
    /// 实时记录供 HUD 和 --capture 导出
    raw_lum: f32,
    filtered_lum: f32,
    samples: Vec<LuminanceSample>,
}

fn main() {
    let capture_mode = std::env::args().any(|arg| arg == "--capture");

    App::new()
        .insert_resource(ClearColor(Color::srgb(0.045, 0.055, 0.085)))
        .insert_resource(DemoConfig::new(capture_mode))
        .insert_resource(FlashGuardState::default())
        .add_plugins((
            DefaultPlugins.set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Bevy 0.20.1 WESL Flash Guard Demo".into(),
                    resolution: WindowResolution::new(1280, 720),
                    resizable: false,
                    ..default()
                }),
                ..default()
            }),
            FullscreenMaterialPlugin::<FlashGuardSettings>::default(),
        ))
        .add_systems(Startup, setup_scene)
        .add_systems(
            Update,
            (
                handle_input,
                drive_explosions,
                update_explosions_and_sparks,
                update_flash_guard,
                update_hud,
                handle_capture_script,
            )
                .chain(),
        )
        .run();
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    commands.spawn((Camera2d, FlashGuardSettings::default()));

    // 背景参考网格（低亮度深灰蓝，让爆炸高对比闪光更清晰）
    let grid_color = Color::srgb(0.10, 0.13, 0.19);
    let line_h = meshes.add(Rectangle::new(1280.0, 1.5));
    let line_v = meshes.add(Rectangle::new(1.5, 720.0));
    let grid_mat = materials.add(ColorMaterial::from_color(grid_color));

    for i in -4..=4 {
        commands.spawn((
            Mesh2d(line_h.clone()),
            MeshMaterial2d(grid_mat.clone()),
            Transform::from_xyz(0.0, i as f32 * 80.0, -10.0),
        ));
    }
    for i in -7..=7 {
        commands.spawn((
            Mesh2d(line_v.clone()),
            MeshMaterial2d(grid_mat.clone()),
            Transform::from_xyz(i as f32 * 80.0, 0.0, -10.0),
        ));
    }

    // 中心竞技场目标环
    let ring_mesh = meshes.add(Annulus::new(150.0, 153.0));
    let ring_mat = materials.add(ColorMaterial::from_color(Color::srgb(0.18, 0.24, 0.34)));
    commands.spawn((
        Mesh2d(ring_mesh),
        MeshMaterial2d(ring_mat),
        Transform::from_xyz(0.0, 0.0, -9.0),
    ));

    // 左上角 RAW 标签
    commands.spawn((
        Text::new("LEFT: RAW (Unfiltered)"),
        TextFont {
            font_size: FontSize::Px(20.0),
            ..default()
        },
        TextColor(Color::srgb(0.95, 0.55, 0.45)),
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(16.0),
            left: Val::Px(20.0),
            ..default()
        },
        SplitLabelRaw,
    ));

    // 右上角 FILTERED 标签
    commands.spawn((
        Text::new("RIGHT: FILTERED (WESL FlashGuard)"),
        TextFont {
            font_size: FontSize::Px(20.0),
            ..default()
        },
        TextColor(Color::srgb(0.45, 0.92, 0.72)),
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(16.0),
            right: Val::Px(20.0),
            ..default()
        },
        SplitLabelFiltered,
    ));

    // 底部状态 HUD
    commands.spawn((
        Text::new("Initializing..."),
        TextFont {
            font_size: FontSize::Px(14.0),
            ..default()
        },
        TextColor(Color::srgb(0.86, 0.89, 0.94)),
        Node {
            position_type: PositionType::Absolute,
            bottom: Val::Px(16.0),
            left: Val::Px(20.0),
            ..default()
        },
        StatusHudText,
    ));
}

fn spawn_explosion(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ColorMaterial>,
    center: Vec2,
    scale: f32,
    saturated_red: bool,
    rng: &mut DemoConfig,
) {
    let circle = meshes.add(Circle::new(1.0));

    // 1. 外层冲击波（饱和红或炽橙）
    let outer_color = if saturated_red {
        LinearRgba::new(0.98, 0.04, 0.03, 0.92)
    } else {
        LinearRgba::new(1.0, 0.28, 0.04, 0.90)
    };
    commands.spawn((
        Mesh2d(circle.clone()),
        MeshMaterial2d(materials.add(ColorMaterial::from_color(Color::LinearRgba(outer_color)))),
        Transform::from_xyz(center.x, center.y, 1.0).with_scale(Vec3::splat(24.0 * scale)),
        ExplosionLayer {
            age: 0.0,
            lifetime: 0.34,
            start_radius: 28.0 * scale,
            end_radius: 260.0 * scale,
            base_color: outer_color,
            luminance_weight: 0.26,
        },
    ));

    // 2. 中层烈焰核心
    let mid_color = if saturated_red {
        LinearRgba::new(1.0, 0.09, 0.05, 0.96)
    } else {
        LinearRgba::new(1.0, 0.62, 0.12, 0.96)
    };
    commands.spawn((
        Mesh2d(circle.clone()),
        MeshMaterial2d(materials.add(ColorMaterial::from_color(Color::LinearRgba(mid_color)))),
        Transform::from_xyz(center.x, center.y, 2.0).with_scale(Vec3::splat(18.0 * scale)),
        ExplosionLayer {
            age: 0.0,
            lifetime: 0.24,
            start_radius: 20.0 * scale,
            end_radius: 175.0 * scale,
            base_color: mid_color,
            luminance_weight: 0.36,
        },
    ));

    // 3. 内层刺眼白闪核（短促高能，模拟典型 2D 爆炸闪光）
    let core_color = LinearRgba::new(1.0, 0.97, 0.92, 1.0);
    commands.spawn((
        Mesh2d(circle.clone()),
        MeshMaterial2d(materials.add(ColorMaterial::from_color(Color::LinearRgba(core_color)))),
        Transform::from_xyz(center.x, center.y, 3.0).with_scale(Vec3::splat(16.0 * scale)),
        ExplosionLayer {
            age: 0.0,
            lifetime: 0.14,
            start_radius: 18.0 * scale,
            end_radius: 118.0 * scale,
            base_color: core_color,
            luminance_weight: 0.55,
        },
    ));

    // 4. 飞散火星粒子（左右对称成对，保证分屏对比公平）
    let spark_mesh = meshes.add(Rectangle::new(7.0, 3.0));
    for i in 0..10 {
        let angle = (i as f32 / 10.0) * std::f32::consts::TAU + rng.next_f32() * 0.22;
        let speed = (160.0 + rng.next_f32() * 240.0) * scale;
        let spark_color = if saturated_red && i % 2 == 0 {
            LinearRgba::new(1.0, 0.14, 0.08, 1.0)
        } else {
            LinearRgba::new(1.0, 0.85, 0.35, 1.0)
        };
        let vel = Vec2::from_angle(angle) * speed;
        commands.spawn((
            Mesh2d(spark_mesh.clone()),
            MeshMaterial2d(materials.add(ColorMaterial::from_color(Color::LinearRgba(spark_color)))),
            Transform::from_xyz(center.x, center.y, 4.0)
                .with_rotation(Quat::from_rotation_z(angle)),
            SparkParticle {
                velocity: vel,
                age: 0.0,
                lifetime: 0.38 + rng.next_f32() * 0.16,
                base_color: spark_color,
            },
        ));
    }
}

fn handle_input(
    keyboard: Res<ButtonInput<KeyCode>>,
    mut config: ResMut<DemoConfig>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    if config.capture_mode {
        return;
    }

    if keyboard.just_pressed(KeyCode::KeyM) {
        config.mode = match config.mode {
            DemoMode::SingleBurst => DemoMode::ChainOverload,
            DemoMode::ChainOverload => DemoMode::SingleBurst,
        };
    }
    if keyboard.just_pressed(KeyCode::KeyC) {
        config.split_enabled = !config.split_enabled;
    }
    if keyboard.just_pressed(KeyCode::KeyG) {
        config.guard_enabled = !config.guard_enabled;
    }
    if keyboard.just_pressed(KeyCode::Space) {
        spawn_explosion(
            &mut commands,
            &mut meshes,
            &mut materials,
            Vec2::ZERO,
            1.15,
            false,
            &mut config,
        );
    }
}

fn drive_explosions(
    time: Res<Time>,
    mut config: ResMut<DemoConfig>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    let dt = if config.capture_mode {
        1.0 / 60.0
    } else {
        time.delta_secs().min(0.05)
    };
    config.sim_time += dt;
    config.frame += 1;

    if config.capture_mode {
        // 确定性脚本时间轴：
        // 1) frame 26 (t=0.43s): 单发中心大爆炸（预算充裕，不应触发压制）
        if config.frame == 26 {
            config.mode = DemoMode::SingleBurst;
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::ZERO,
                1.25,
                false,
                &mut config,
            );
        }

        // 2) frame 72..=216 (t=1.2s..3.6s): 每 9 帧 (~6.7 次/秒) 触发一次高能红白连爆
        if config.frame >= 72 && config.frame <= 216 && (config.frame - 72) % 9 == 0 {
            config.mode = DemoMode::ChainOverload;
            let wave = (config.frame - 72) / 9;
            let saturated_red = wave % 2 == 1;
            // 正中主爆
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(0.0, ((wave % 3) as f32 - 1.0) * 42.0),
                1.22,
                saturated_red,
                &mut config,
            );
            // 左右完全镜像对称的副爆，让分屏左右两侧严格对照
            let ox = 170.0 + ((wave % 2) as f32) * 55.0;
            let oy = if wave % 2 == 0 { 95.0 } else { -95.0 };
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(-ox, oy),
                0.85,
                !saturated_red,
                &mut config,
            );
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(ox, oy),
                0.85,
                !saturated_red,
                &mut config,
            );
        }
        return;
    }

    if config.mode == DemoMode::ChainOverload {
        config.chain_timer += dt;
        if config.chain_timer >= 0.15 {
            config.chain_timer -= 0.15;
            let saturated_red = config.next_f32() > 0.45;
            let y_jitter = (config.next_f32() - 0.5) * 180.0;
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(0.0, y_jitter),
                1.15,
                saturated_red,
                &mut config,
            );
            let ox = 150.0 + config.next_f32() * 140.0;
            let oy = (config.next_f32() - 0.5) * 260.0;
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(-ox, oy),
                0.8,
                !saturated_red,
                &mut config,
            );
            spawn_explosion(
                &mut commands,
                &mut meshes,
                &mut materials,
                Vec2::new(ox, oy),
                0.8,
                !saturated_red,
                &mut config,
            );
        }
    }
}

fn update_explosions_and_sparks(
    time: Res<Time>,
    config: Res<DemoConfig>,
    mut commands: Commands,
    mut materials: ResMut<Assets<ColorMaterial>>,
    mut layers: Query<(
        Entity,
        &mut ExplosionLayer,
        &mut Transform,
        &MeshMaterial2d<ColorMaterial>,
    )>,
    mut sparks: Query<(
        Entity,
        &mut SparkParticle,
        &mut Transform,
        &MeshMaterial2d<ColorMaterial>,
    ), Without<ExplosionLayer>>,
) {
    let dt = if config.capture_mode {
        1.0 / 60.0
    } else {
        time.delta_secs().min(0.05)
    };

    for (entity, mut layer, mut transform, mat_handle) in &mut layers {
        layer.age += dt;
        let t = (layer.age / layer.lifetime).clamp(0.0, 1.0);
        if t >= 1.0 {
            commands.entity(entity).despawn();
            continue;
        }
        // 快扩缓收曲线
        let ease = 1.0 - (1.0 - t).powi(3);
        let radius = layer.start_radius + (layer.end_radius - layer.start_radius) * ease;
        transform.scale = Vec3::splat(radius);

        let alpha = (1.0 - t).powf(1.6) * layer.base_color.alpha;
        if let Some(mut mat) = materials.get_mut(&mat_handle.0) {
            mat.color = Color::LinearRgba(LinearRgba::new(
                layer.base_color.red,
                layer.base_color.green,
                layer.base_color.blue,
                alpha,
            ));
        }
    }

    for (entity, mut spark, mut transform, mat_handle) in &mut sparks {
        spark.age += dt;
        let t = (spark.age / spark.lifetime).clamp(0.0, 1.0);
        if t >= 1.0 {
            commands.entity(entity).despawn();
            continue;
        }
        transform.translation.x += spark.velocity.x * dt;
        transform.translation.y += spark.velocity.y * dt;
        spark.velocity *= 1.0 - 2.4 * dt;

        if let Some(mut mat) = materials.get_mut(&mat_handle.0) {
            mat.color = Color::LinearRgba(LinearRgba::new(
                spark.base_color.red,
                spark.base_color.green,
                spark.base_color.blue,
                (1.0 - t) * spark.base_color.alpha,
            ));
        }
    }
}

fn soft_compress_cpu(lum: f32, ceiling: f32) -> f32 {
    if lum <= ceiling {
        return lum;
    }
    let excess = lum - ceiling;
    let knee = 0.25;
    ceiling + (excess * knee) / (excess + knee)
}

fn update_flash_guard(
    time: Res<Time>,
    config: Res<DemoConfig>,
    layers: Query<(&ExplosionLayer, &Transform)>,
    mut state: ResMut<FlashGuardState>,
    mut settings_q: Query<&mut FlashGuardSettings>,
) {
    let dt = if config.capture_mode {
        1.0 / 60.0
    } else {
        time.delta_secs().min(0.05)
    };
    let now = config.sim_time;

    // 1. 估算当前帧屏幕核心区域相对亮度（基础暗背景 + 活跃爆炸面积加权贡献）
    let mut burst_lum = 0.0_f32;
    let mut red_flash_energy = 0.0_f32;
    let screen_area = 1280.0_f32 * 720.0_f32;

    for (layer, transform) in &layers {
        let t = (layer.age / layer.lifetime).clamp(0.0, 1.0);
        let alpha = (1.0 - t).powf(1.6) * layer.base_color.alpha;
        let r = transform.scale.x;
        let area_ratio = (std::f32::consts::PI * r * r / screen_area).clamp(0.0, 1.0);
        let c = layer.base_color;
        let pixel_lum = 0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue;
        burst_lum += pixel_lum * alpha * (0.25 + area_ratio * 2.2) * layer.luminance_weight;

        let sum = c.red + c.green + c.blue + 1e-4;
        if c.red / sum >= 0.80 {
            red_flash_energy += alpha * (0.2 + area_ratio * 2.0);
        }
    }

    let base_lum = 0.018;
    let raw_lum = (base_lum + burst_lum).clamp(0.0, 1.0);

    // 2. WCAG 2.2 闪光上升沿检测：ΔL >= 0.10 且暗态 < 0.80，或强饱和红突增
    let delta_lum = raw_lum - state.prev_lum;
    let is_flash_edge = (delta_lum >= 0.10 && state.prev_lum < 0.80) || red_flash_energy >= 0.35;
    if is_flash_edge && (now - state.last_flash_mark) >= 0.09 {
        state.flash_events.push_back(now);
        state.last_flash_mark = now;
    }
    state.prev_lum = raw_lum;

    // 清理 1.0 秒滑窗外的旧事件
    while let Some(&front) = state.flash_events.front() {
        if now - front > 1.0 {
            state.flash_events.pop_front();
        } else {
            break;
        }
    }

    // 3. 超过每秒 2 次即提前预警爬坡，达到 WCAG 3 次/秒红线时全额压制
    let flashes_1s = state.flash_events.len();
    let target_attenuation = if !config.guard_enabled {
        0.0
    } else if flashes_1s <= 2 {
        0.0
    } else {
        // 3 次 -> 0.72，4 次 -> 0.88，5+ 次 -> 1.0
        (0.56 + (flashes_1s as f32 - 2.0) * 0.16).clamp(0.0, 1.0)
    };

    // 快攻慢放包络：避免第 3 闪漏网，也避免压制刚解除就剧烈反弹
    let rate = if target_attenuation > state.attenuation {
        18.0
    } else {
        1.4
    };
    let alpha = 1.0 - (-rate * dt).exp();
    state.attenuation += (target_attenuation - state.attenuation) * alpha;

    // 同步估算滤波后的相对亮度，供曲线记录与 HUD 展示
    let max_lum = 0.24;
    let dynamic_ceiling = 1.0 + (max_lum - 1.0) * state.attenuation;
    let filtered_lum = if state.attenuation > 0.001 {
        soft_compress_cpu(raw_lum, dynamic_ceiling)
    } else {
        raw_lum
    };

    state.raw_lum = raw_lum;
    state.filtered_lum = filtered_lum;

    if config.capture_mode {
        let attenuation = state.attenuation;
        state.samples.push(LuminanceSample {
            time: now,
            raw_lum,
            filtered_lum,
            flashes_1s,
            attenuation,
        });
    }

    // 4. 写入 GPU Uniform
    if let Ok(mut settings) = settings_q.single_mut() {
        settings.attenuation = state.attenuation;
        settings.max_luminance = max_lum;
        settings.red_suppression = 0.85;
        settings.split_x = if config.split_enabled {
            0.5
        } else if config.guard_enabled {
            0.0
        } else {
            1.0
        };
    }
}

fn update_hud(
    config: Res<DemoConfig>,
    state: Res<FlashGuardState>,
    mut hud_q: Query<&mut Text, With<StatusHudText>>,
    mut raw_vis: Query<&mut Visibility, (With<SplitLabelRaw>, Without<SplitLabelFiltered>)>,
    mut fil_vis: Query<&mut Visibility, (With<SplitLabelFiltered>, Without<SplitLabelRaw>)>,
) {
    let split_v = if config.split_enabled {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
    if let Ok(mut v) = raw_vis.single_mut() {
        *v = split_v;
    }
    if let Ok(mut v) = fil_vis.single_mut() {
        *v = split_v;
    }

    if let Ok(mut text) = hud_q.single_mut() {
        let mode_str = match config.mode {
            DemoMode::SingleBurst => "SingleBurst",
            DemoMode::ChainOverload => "ChainOverload (6.7/s)",
        };
        **text = format!(
            "Mode: {mode_str} | Flashes/1s: {} | Attenuation: {:.2} | Lum: {:.2} -> {:.2} | [Space] Burst  [M] Mode  [C] Split  [G] Guard",
            state.flash_events.len(),
            state.attenuation,
            state.raw_lum,
            state.filtered_lum,
        );
    }
}

fn handle_capture_script(
    mut commands: Commands,
    mut config: ResMut<DemoConfig>,
    state: Res<FlashGuardState>,
    mut exit: MessageWriter<AppExit>,
) {
    if !config.capture_mode {
        return;
    }

    let out_dir = Path::new("capture");
    let _ = fs::create_dir_all(out_dir);

    // 1) 单发爆炸峰值（frame 30, t=0.50s）
    if config.frame == 30 && !config.captured_single {
        config.captured_single = true;
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(out_dir.join("single_burst.png")));
    }

    // 2) 高频连爆叠加峰值（frame 157, t=2.62s）
    if config.frame == 157 && !config.captured_chain {
        config.captured_chain = true;
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(out_dir.join("chain_overload_split.png")));
    }

    // 3) 导出 CSV 并在截屏落盘后退出（保留 2.4s 恢复期，完整记录慢释放过程）
    if config.frame >= 360 && !config.csv_written {
        config.csv_written = true;
        let mut csv = String::from("time_s,raw_lum,filtered_lum,flashes_1s,attenuation\n");
        for s in &state.samples {
            csv.push_str(&format!(
                "{:.4},{:.4},{:.4},{},{:.4}\n",
                s.time, s.raw_lum, s.filtered_lum, s.flashes_1s, s.attenuation
            ));
        }
        let _ = fs::write(out_dir.join("luminance_log.csv"), csv);
    }

    if config.frame >= 370 {
        exit.write(AppExit::Success);
    }
}
