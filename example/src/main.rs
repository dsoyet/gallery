use gallery::{Player, Projection, Start, State};
use std::{path::PathBuf, sync::Arc, time::Duration};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

struct Host {
    path: PathBuf,
    proxy: EventLoopProxy<State>,
    player: Option<Player>,
    cursor: Option<(f32, f32)>,
    failed: bool,
}

impl ApplicationHandler<State> for Host {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.player.is_some() {
            return;
        }
        let window = Arc::new(
            el.create_window(Window::default_attributes().with_resizable(false))
                .unwrap(),
        );
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = Arc::new(instance.create_surface(window).unwrap());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let mut config = surface
            .get_default_config(&adapter, size.width, size.height)
            .unwrap();
        config.format = wgpu::TextureFormat::Bgra8Unorm;
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);
        let proxy = self.proxy.clone();
        self.player = Some(
            Player::open(
                &self.path,
                Start::At(Duration::ZERO),
                Projection::Auto,
                &device,
                &queue,
                surface,
                move |state| {
                    let _ = proxy.send_event(state);
                },
            )
            .unwrap(),
        );
    }

    fn user_event(&mut self, el: &ActiveEventLoop, state: State) {
        let p = self.player.as_ref().unwrap();
        eprintln!(
            "{state:?} position={:?} duration={:?}",
            p.position(),
            p.duration()
        );
        self.failed = matches!(state, State::Failed(_));
        el.exit();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(p) = &self.player else { return };
        match event {
            WindowEvent::CloseRequested => p.stop(),
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::Escape) => p.stop(),
                    PhysicalKey::Code(KeyCode::Space) if !event.repeat => {
                        p.set_paused(p.state() != State::Paused)
                    }
                    PhysicalKey::Code(KeyCode::ArrowLeft) => p.seek(-1),
                    PhysicalKey::Code(KeyCode::ArrowRight) => p.seek(1),
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => p.drag(state == ElementState::Pressed),
            WindowEvent::CursorMoved { position, .. } => {
                let next = (position.x as f32, position.y as f32);
                if let Some((x, y)) = self.cursor.replace(next) {
                    p.motion(next.0 - x, next.1 - y, 0.);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => p.motion(
                0.,
                0.,
                match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / 120.,
                },
            ),
            _ => {}
        }
    }
}

fn main() -> std::process::ExitCode {
    let path = std::env::args_os()
        .nth(1)
        .expect("usage: gallery-host VIDEO");
    let el = EventLoop::<State>::with_user_event().build().unwrap();
    el.set_control_flow(ControlFlow::Wait);
    let mut host = Host {
        path: path.into(),
        proxy: el.create_proxy(),
        player: None,
        cursor: None,
        failed: false,
    };
    el.run_app(&mut host).unwrap();
    if host.failed {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}
