use super::{platform, state::Editor, ui::Root};
use crate::perception::{self, selector};
use bevy::{
    asset::RenderAssetUsages,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    window::{
        MonitorSelection, PrimaryWindow, RawHandleWrapper, WindowMode, WindowPosition,
        WindowResolution,
    },
};
use xcap::image::RgbaImage;

#[derive(Resource)]
pub struct Selection {
    frame: RgbaImage,
    start: Option<Vec2>,
    position: WindowPosition,
    resolution: WindowResolution,
}

#[derive(Component)]
pub struct Outline;

fn texture(images: &mut Assets<Image>, width: u32, height: u32, pixels: Vec<u8>) -> Handle<Image> {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = bevy::image::ImageSampler::nearest();
    images.add(image)
}

pub fn preview(editor: &Editor, images: &mut Assets<Image>) -> Option<Handle<Image>> {
    let path = &editor.image()?.template;
    if path.is_empty() {
        return None;
    }
    let image = if let Some(bytes) = editor.pending.get(path) {
        xcap::image::load_from_memory(bytes).ok()?
    } else {
        xcap::image::open(editor.doc.base().join(path)).ok()?
    };
    let small = image.thumbnail(280, 104).to_rgba8();
    Some(texture(
        images,
        small.width(),
        small.height(),
        small.into_raw(),
    ))
}

pub fn begin(
    commands: &mut Commands,
    window: &mut Window,
    handle: &RawHandleWrapper,
    images: &mut Assets<Image>,
) -> Result<(), String> {
    let monitor = perception::primary_monitor()?;
    let frame = platform::without_window(platform::hwnd(handle), || monitor.capture_image())
        .map_err(|e| format!("截屏失败 · {e}"))?;
    let frozen = texture(
        images,
        frame.width(),
        frame.height(),
        frame.as_raw().clone(),
    );
    commands.insert_resource(Selection {
        frame,
        start: None,
        position: window.position,
        resolution: window.resolution.clone(),
    });
    window.mode = WindowMode::BorderlessFullscreen(MonitorSelection::Primary);
    commands
        .spawn((
            Root,
            ImageNode::new(frozen),
            Node {
                width: percent(100),
                height: percent(100),
                ..default()
            },
        ))
        .with_children(|p| {
            p.spawn((
                Text::new("拖动选择识别区域     /     Esc 取消"),
                TextFont {
                    font: bevy::text::FontSource::system_ui(),
                    font_size: FontSize::Px(16.),
                    ..default()
                },
                TextColor(Color::WHITE),
                BackgroundColor(Color::srgba(0.04, 0.07, 0.1, 0.9)),
                Node {
                    position_type: PositionType::Absolute,
                    top: px(20),
                    left: px(20),
                    padding: UiRect::axes(px(15), px(8)),
                    ..default()
                },
            ));
            p.spawn((
                Outline,
                Node {
                    display: Display::None,
                    position_type: PositionType::Absolute,
                    border: UiRect::all(px(2)),
                    ..default()
                },
                BorderColor::all(Color::srgb_u8(98, 230, 193)),
                BackgroundColor(Color::srgba(0.3, 0.95, 0.75, 0.1)),
            ));
        });
    Ok(())
}

pub fn select(
    mut commands: Commands,
    mut selection: ResMut<Selection>,
    mut editor: ResMut<Editor>,
    mut window: Single<&mut Window, With<PrimaryWindow>>,
    mut outline: Single<&mut Node, With<Outline>>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut close: MessageReader<bevy::window::WindowCloseRequested>,
) {
    if keys.just_pressed(KeyCode::Escape) || close.read().next().is_some() {
        editor.feedback("已取消截图");
    } else {
        let Some(end) = window.cursor_position() else {
            return;
        };
        if mouse.just_pressed(MouseButton::Left) {
            selection.start = Some(end);
        }
        let Some(start) = selection.start else { return };
        selector::show_rectangle(&mut outline, start, end);
        if !mouse.just_released(MouseButton::Left) {
            return;
        }
        selection.start = None;
        let frame = &selection.frame;
        let scale =
            Vec2::new(frame.width() as f32, frame.height() as f32) / window.resolution.size();
        let Some(region) =
            selector::bounds(start * scale, end * scale, frame.width(), frame.height())
        else {
            outline.display = Display::None;
            return;
        };
        match perception::crop_rgba(frame.as_raw(), frame.width(), frame.height(), region)
            .and_then(|data| perception::encode_template(&data, region))
        {
            Ok(bytes) => editor.capture(bytes, region),
            Err(error) => editor.fail(error),
        }
    }
    window.mode = WindowMode::Windowed;
    window.position = selection.position;
    window.resolution = selection.resolution.clone();
    commands.remove_resource::<Selection>();
    editor.redraw = true;
}
