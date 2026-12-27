//! GDI paints while Bevy prepares the real window. The popup has no
//! taskbar entry and never requests activation or changes the game window.
use super::{
    Area, LIMIT, Signal,
    picture::{Art, Frame},
};
use bevy::prelude::*;
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};
use winsafe::{self as w, co, gui, prelude::*};

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub(super) surface: Surface,
    outer: IVec2,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Surface {
    picture: Area,
    // Windows can still be drawing the title bar after reporting maximized.
    // Keep it covered until the handoff or a real restore.
    work: Option<Area>,
}

impl Surface {
    fn bounds(self) -> Area {
        self.work.unwrap_or(self.picture)
    }

    fn track(self, picture: Area, maximized: bool, placed: bool) -> Self {
        if self.work.is_some() && !placed {
            return self;
        }
        // Never stretch a strip back to the old monitor if the player
        // moved the window. Only the title inset can change in place.
        let work = self.work.filter(|work| {
            maximized
                && work.origin.x == picture.origin.x
                && work.size.x == picture.size.x
                && work.origin.y <= picture.origin.y
                && i64::from(work.origin.y) + i64::from(work.size.y)
                    == i64::from(picture.origin.y) + i64::from(picture.size.y)
        });
        Self { picture, work }
    }

    fn top(self) -> i32 {
        self.picture.origin.y - self.bounds().origin.y
    }

    fn copy(self, dc: &w::HDC, mem: &w::HDC, source: w::SIZE) -> w::AnyResult<()> {
        // Extend the top row into the title strip. The painting and its
        // reference samples keep the game viewport's size and alignment.
        let top = self.top();
        let width = self.picture.size.x.cast_signed();
        if top > 0 {
            dc.StretchBlt(
                w::POINT::default(),
                w::SIZE::with(width, top),
                mem,
                w::POINT::default(),
                w::SIZE::with(source.cx, 1),
                co::ROP::SRCCOPY,
            )?;
        }
        dc.StretchBlt(
            w::POINT::with(0, top),
            w::SIZE::with(width, self.picture.size.y.cast_signed()),
            mem,
            w::POINT::default(),
            source,
            co::ROP::SRCCOPY,
        )?;
        Ok(())
    }
}

impl Plan {
    pub(super) fn place(self, window: &mut Window) {
        window.position = bevy::window::WindowPosition::At(self.outer);
        // A scale override asks winit for physical pixels at creation.
        // Remove it before the first layout, when the desktop scale is known.
        window.resolution = bevy::window::WindowResolution::new(
            self.surface.picture.size.x,
            self.surface.picture.size.y,
        )
        .with_scale_factor_override(1.0);
    }
}

pub(super) fn initial(
    (corner, size, maximized): (Option<IVec2>, UVec2, bool),
) -> w::AnyResult<Plan> {
    let point = corner.unwrap_or_default();
    let monitor = w::HMONITOR::MonitorFromPoint(
        w::POINT::with(point.x, point.y),
        co::MONITOR::DEFAULTTOPRIMARY,
    );
    let display = monitor.GetMonitorInfo()?;
    let work = display.rcWork;
    let origin = IVec2::new(work.left, work.top);
    let end = IVec2::new(work.right, work.bottom);
    let border = w::AdjustWindowRectEx(
        w::RECT::default(),
        co::WS::OVERLAPPEDWINDOW,
        false,
        co::WS_EX::default(),
    )?;
    let inset = IVec2::new(-border.left, -border.top);
    let screen = display.rcMonitor;
    let corner = corner.filter(|p| {
        crate::window_size::fits(
            *p,
            size,
            IVec2::new(screen.left, screen.top),
            UVec2::new(
                (screen.right - screen.left).cast_unsigned(),
                (screen.bottom - screen.top).cast_unsigned(),
            ),
        )
    });
    Ok(plan(corner, size, maximized, origin, end, inset))
}

// WindowPosition is the outer corner. The undecorated picture covers
// only the drawing area below the title bar.
fn plan(
    corner: Option<IVec2>,
    size: UVec2,
    maximized: bool,
    origin: IVec2,
    end: IVec2,
    inset: IVec2,
) -> Plan {
    let available = (end - origin).max(IVec2::ONE).as_uvec2();
    let picture = if maximized {
        let top = (inset.y - inset.x).clamp(0, (end.y - origin.y).max(1) - 1);
        Area {
            origin: origin + IVec2::new(0, top),
            size: available - UVec2::new(0, top.cast_unsigned()),
        }
    } else {
        let size = size.min(available).max(UVec2::ONE);
        let last = (end - size.as_ivec2()).max(origin);
        let origin = corner.map_or_else(
            || origin + (last - origin) / 2,
            |p| p.saturating_add(inset).clamp(origin, last),
        );
        Area { origin, size }
    };
    Plan {
        outer: picture.origin - inset,
        surface: Surface {
            picture,
            work: maximized.then_some(Area {
                origin,
                size: available,
            }),
        },
    }
}

// A launcher can disappear before the game first takes focus. Only
// yield on a switch away after the game has actually been in front.
fn yielded(seen: &Cell<bool>, current: Option<(u32, u32)>, own: u32) -> bool {
    let Some((_, process)) = current else {
        return false;
    };
    if process == own {
        seen.set(true);
        return false;
    }
    seen.get()
}

// Read the current drawing bounds on the popup's own timer. Replaying
// positions from a prior game frame briefly moved it back after a resize.
fn current(window: &w::HWND) -> w::AnyResult<Area> {
    let rect = window.GetClientRect()?;
    let point = window.ClientToScreen(w::POINT::default())?;
    Ok(Area {
        origin: IVec2::new(point.x, point.y),
        size: UVec2::new(rect.right.cast_unsigned(), rect.bottom.cast_unsigned()),
    })
}

fn place(hwnd: &w::HWND, area: Area) -> w::AnyResult<()> {
    let Area { origin, size } = area;
    hwnd.SetWindowPos(
        w::HwndPlace::None,
        w::POINT::with(origin.x, origin.y),
        w::SIZE::with(size.x.cast_signed(), size.y.cast_signed()),
        co::SWP::NOZORDER | co::SWP::NOACTIVATE,
    )?;
    Ok(())
}

fn popup(initial: Area) -> gui::WindowMain {
    gui::WindowMain::new(gui::WindowMainOpts {
        class_name: "MAOpeningPainting",
        size: (initial.size.x.cast_signed(), initial.size.y.cast_signed()),
        class_bg_brush: gui::Brush::None,
        style: co::WS::POPUP,
        ex_style: co::WS_EX::NOACTIVATE
            | co::WS_EX::TOOLWINDOW
            | co::WS_EX::TOPMOST
            | co::WS_EX::LAYERED
            | co::WS_EX::TRANSPARENT,
        ..Default::default()
    })
}

pub(super) fn show(
    signal: &Arc<Signal>,
    initial: Surface,
    start: Instant,
    art: Art,
) -> w::AnyResult<()> {
    let seen = Cell::new(false);
    let area = std::rc::Rc::new(Cell::new(initial));
    let frame = RefCell::new(art.draw(initial.picture.size));
    if signal.stop.load(Ordering::Acquire) || start.elapsed() >= LIMIT {
        return Ok(());
    }
    let wnd = popup(initial.bounds());
    let create = wnd.clone();
    wnd.on().wm_create(move |_| {
        // Layered and transparent together let clicks fall through,
        // even to a different thread. Keep the image itself opaque.
        create
            .hwnd()
            .SetLayeredWindowAttributes(w::COLORREF::default(), 255, co::LWA::ALPHA)?;
        place(create.hwnd(), initial.bounds())?;
        create.hwnd().SetTimer(1, 32, None)?;
        Ok(0)
    });
    wnd.on().wm_erase_bkgnd(|_| Ok(1));
    let paint = wnd.clone();
    let bounds = area.clone();
    let extent = Cell::new(initial.picture.size);
    let first = Cell::new(true);
    let timing = signal.clone();
    wnd.on().wm_paint(move || {
        let surface = bounds.get();
        let size = surface.picture.size;
        let dc = paint.hwnd().BeginPaint()?;
        let mut frame = frame.borrow_mut();
        if first.get() || extent.get() != size {
            if extent.replace(size) != size {
                *frame = art.draw(size);
            }
            if let Ok(mut reference) = timing.reference.lock() {
                *reference = Some(super::matching::Reference::new(&frame, size));
            }
        }
        let source = w::SIZE::with(frame.size.x.cast_signed(), frame.size.y.cast_signed());
        super::START.get_or_init(Instant::now);
        // Restore just the pixels under the spinner once GDI has copied them.
        // A full copy per tick would allocate up to 8 MiB every 32 ms.
        let mut saved = Vec::with_capacity(12 * 81);
        spinner(&mut frame, super::angle().unwrap_or_default(), &mut saved);
        let bitmap = w::HBITMAP::CreateBitmap(source, 1, 32, frame.bytes.as_mut_ptr())?;
        for (offset, pixel) in saved.into_iter().rev() {
            frame.bytes[offset..offset + 4].copy_from_slice(&pixel);
        }
        let mem = dc.CreateCompatibleDC()?;
        let _selected = mem.SelectObject(&*bitmap)?;
        surface.copy(&dc, &mem, source)?;
        if first.replace(false) {
            let _ = timing.drawn.set(start.elapsed());
            info!(elapsed=?start.elapsed(),?size,"First CPU painting drawn");
        }
        Ok(())
    });
    let tick = wnd.clone();
    let signal = signal.clone();
    wnd.on().wm_timer(1, move || {
        let front = w::HWND::GetForegroundWindow();
        let identity = front.as_ref().map(w::HWND::GetWindowThreadProcessId);
        if signal.stop.load(Ordering::Acquire)
            || start.elapsed() >= LIMIT
            || yielded(&seen, identity, std::process::id())
        {
            tick.close();
            return Ok(());
        }
        if seen.get()
            && let Some(front) = front
        {
            if front.IsIconic() || !front.IsWindowVisible() {
                tick.close();
                return Ok(());
            }
            // Check the state before reading the rectangle so an old
            // restore rectangle cannot be paired with a later maximize.
            let placed = signal.placed.load(Ordering::Acquire);
            let maximized = front.IsZoomed();
            if let Ok(next) = current(&front)
                && next.size.min_element() > 0
            {
                let next = area.get().track(next, maximized, placed);
                if area.replace(next).bounds() != next.bounds() {
                    place(tick.hwnd(), next.bounds())?;
                }
            }
        }
        tick.hwnd().InvalidateRect(None, false)?;
        Ok(())
    });
    wnd.run_main(Some(co::SW::SHOWNOACTIVATE))?;
    Ok(())
}

fn spinner(frame: &mut Frame, angle: f32, saved: &mut Vec<(usize, [u8; 4])>) {
    let bytes = &mut frame.bytes;
    let size = frame.size;
    let centre = size.as_vec2() * Vec2::new(0.5, 0.87);
    for dot in 0_u8..12 {
        let intensity = f32::from(dot + 1) / 12.;
        let theta = angle + f32::from(dot) * std::f32::consts::TAU / 12.;
        let point = centre + Vec2::from_angle(theta) * 14.;
        let IVec2 { x, y } = point.as_ivec2();
        for row in (y - 4).max(0)..=(y + 4).min(size.y.cast_signed() - 1) {
            for col in (x - 4).max(0)..=(x + 4).min(size.x.cast_signed() - 1) {
                let distance = IVec2::new(col, row).as_vec2().distance(point);
                let alpha =
                    (1.75 + 1.75 * intensity - distance).clamp(0., 1.) * (0.14 + 0.86 * intensity);
                let off = ((row.cast_unsigned() * size.x + col.cast_unsigned()) * 4) as usize;
                saved.push((
                    off,
                    [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]],
                ));
                let ink = Vec3::new(0.1 + 0.54 * intensity, 0.6 + 0.32 * intensity, 1.);
                let base = Vec3::new(
                    f32::from(bytes[off]),
                    f32::from(bytes[off + 1]),
                    f32::from(bytes[off + 2]),
                ) / 255.;
                let color = base.lerp(ink, alpha);
                let bgra = Srgba::rgb(color.x, color.y, color.z).to_u8_array();
                bytes[off..off + 4].copy_from_slice(&bgra);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_picture_yields_to_another_program_even_when_switching_back_to_the_launcher() {
        let launcher = Some((1, 2));
        let previous = Cell::new(false);
        assert!(!yielded(&previous, launcher, 42));
        assert!(!yielded(&previous, None, 42));
        assert!(!yielded(&previous, Some((3, 5)), 42));
        assert!(!yielded(&previous, Some((4, 42)), 42));
        assert!(yielded(&previous, launcher, 42));
    }

    #[test]
    fn a_maximized_cover_keeps_the_title_strip_until_handoff() {
        for (start, inset) in [
            (IVec2::ZERO, IVec2::new(8, 31)),
            (IVec2::new(-2560, 42), IVec2::new(12, 47)),
        ] {
            let work = Area {
                origin: start,
                size: UVec2::new(2560, 1392),
            };
            let initial = plan(
                None,
                UVec2::new(1280, 720),
                true,
                start,
                start + work.size.as_ivec2(),
                inset,
            )
            .surface;
            assert_eq!(initial.bounds(), work);
            let title = inset.y - inset.x;
            assert_eq!(initial.top(), title);
            assert_eq!(initial.picture.origin, start + IVec2::new(0, title));
            assert_eq!(initial.picture.size.y, work.size.y - title.cast_unsigned());
            let mut current = initial;
            for placed in [false, true, true] {
                current = current.track(initial.picture, true, placed);
                assert_eq!(current.bounds(), work);
                assert_eq!(current.top(), title);
            }
        }
    }

    #[test]
    fn only_a_maximized_start_ignores_the_temporary_restore_bounds() {
        let corner = IVec2::new(400, 200);
        let size = UVec2::new(1280, 720);
        let opening = |maximized| {
            plan(
                Some(corner),
                size,
                maximized,
                IVec2::ZERO,
                IVec2::new(2560, 1392),
                IVec2::new(8, 31),
            )
            .surface
        };
        let restored = opening(false).picture;
        let initial = opening(true);
        let mut current = initial;
        for actual in [initial.picture, restored, restored] {
            current = current.track(actual, false, false);
            assert_eq!(current, initial);
        }
        // The desktop can correct the inset. Once maximized, follow even
        // a return to the very bounds that were ignored during startup.
        let actual = Area {
            origin: IVec2::new(0, 24),
            size: UVec2::new(2560, 1368),
        };
        let settled = current.track(actual, true, true);
        assert_eq!(settled.picture, actual);
        assert_eq!(settled.bounds(), initial.bounds());
        assert_eq!(settled.top(), 24);
        let other = Area {
            origin: IVec2::new(-2560, 24),
            ..actual
        };
        assert_eq!(settled.track(other, true, true).bounds(), other);
        assert_eq!(settled.track(restored, false, true), opening(false));
        assert_eq!(opening(false).track(actual, false, false).bounds(), actual);
    }

    #[test]
    fn restore_before_the_first_maximized_timer_tick_follows_the_player() {
        let initial = plan(
            None,
            UVec2::new(1280, 720),
            true,
            IVec2::ZERO,
            IVec2::new(2560, 1392),
            IVec2::new(8, 31),
        )
        .surface;
        let restored = Area {
            origin: IVec2::new(408, 231),
            size: UVec2::new(1280, 720),
        };
        let before = initial.track(restored, false, false);
        assert_eq!(before, initial);
        // The game has maximized and the player has restored between ticks.
        let after = before.track(restored, false, true);
        assert_eq!(after.bounds(), restored);
        assert_eq!(after.picture, restored);
        assert_eq!(after.top(), 0);
    }

    #[test]
    fn the_primary_window_starts_under_the_picture_in_physical_pixels() {
        let start = IVec2::new(-1920, 0);
        let end = IVec2::new(0, 1040);
        let size = UVec2::new(800, 600);
        let saved = IVec2::new(-1600, 140);
        let inset = IVec2::new(8, 31);
        assert!(crate::window_size::fits(
            saved,
            size,
            start,
            (end - start).as_uvec2()
        ));
        assert!(!crate::window_size::fits(
            saved,
            size,
            IVec2::ZERO,
            (end - start).as_uvec2()
        ));
        for (corner, maximized, origin, extent) in [
            (Some(saved), false, saved + inset, size),
            (None, false, IVec2::new(-1360, 220), size),
            (
                Some(saved),
                true,
                IVec2::new(-1920, 23),
                UVec2::new(1920, 1017),
            ),
        ] {
            let plan = plan(corner, size, maximized, start, end, inset);
            let mut window = Window::default();
            plan.place(&mut window);
            assert_eq!(
                plan.surface.picture,
                Area {
                    origin,
                    size: extent
                }
            );
            assert_eq!(
                window.position,
                bevy::window::WindowPosition::At(origin - inset)
            );
            assert_eq!(window.resolution.physical_size(), extent);
            assert_eq!(window.resolution.scale_factor_override(), Some(1.0));
            window.resolution.set_scale_factor(1.5);
            window.resolution.set_scale_factor_override(None);
            assert_eq!(window.resolution.physical_size(), extent);
            assert_eq!(window.resolution.scale_factor(), 1.5);
        }
    }
}
