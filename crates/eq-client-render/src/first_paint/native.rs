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

fn initial((corner, size, maximized): (Option<IVec2>, UVec2, bool)) -> w::AnyResult<Area> {
    let point = corner.unwrap_or_default();
    let monitor = w::HMONITOR::MonitorFromPoint(
        w::POINT::with(point.x, point.y),
        co::MONITOR::DEFAULTTOPRIMARY,
    );
    let work = monitor.GetMonitorInfo()?.rcWork;
    let origin = IVec2::new(work.left, work.top);
    let end = IVec2::new(work.right, work.bottom);
    let available = (end - origin).as_uvec2();
    let border = w::AdjustWindowRectEx(
        w::RECT::default(),
        co::WS::OVERLAPPEDWINDOW,
        false,
        co::WS_EX::default(),
    )?;
    let inset = IVec2::new(-border.left, -border.top);
    if maximized {
        let top = (inset.y - inset.x).clamp(0, (end.y - origin.y).max(1) - 1);
        return Ok(Area {
            origin: origin + IVec2::new(0, top),
            size: available - UVec2::new(0, top.cast_unsigned()),
        });
    }
    let size = size.min(available).max(UVec2::ONE);
    let last = end - size.as_ivec2();
    let origin = corner.map_or((origin + last) / 2, |p| {
        p.saturating_add(inset).clamp(origin, last)
    });
    Ok(Area { origin, size })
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

pub(super) fn show(
    signal: &Arc<Signal>,
    requested: (Option<IVec2>, UVec2, bool),
    start: Instant,
    art: Art,
) -> w::AnyResult<()> {
    let initial = initial(requested)?;
    let area = std::rc::Rc::new(Cell::new(initial));
    let frame = RefCell::new(art.draw(initial.size));
    if signal.stop.load(Ordering::Acquire) || start.elapsed() >= LIMIT {
        return Ok(());
    }
    let wnd = gui::WindowMain::new(gui::WindowMainOpts {
        class_name: "MAOpeningPainting",
        size: (initial.size.x.cast_signed(), initial.size.y.cast_signed()),
        class_bg_brush: gui::Brush::None,
        style: co::WS::POPUP,
        ex_style: co::WS_EX::NOACTIVATE | co::WS_EX::TOOLWINDOW | co::WS_EX::TOPMOST,
        ..Default::default()
    });
    let create = wnd.clone();
    wnd.on().wm_create(move |_| {
        place(create.hwnd(), initial)?;
        create.hwnd().SetTimer(1, 32, None)?;
        Ok(0)
    });
    wnd.on().wm_erase_bkgnd(|_| Ok(1));
    let paint = wnd.clone();
    let bounds = area.clone();
    let extent = Cell::new(initial.size);
    let first = Cell::new(true);
    let timing = signal.clone();
    wnd.on().wm_paint(move || {
        let size = bounds.get().size;
        let dc = paint.hwnd().BeginPaint()?;
        let mut frame = frame.borrow_mut();
        if extent.replace(size) != size {
            *frame = art.draw(size);
        }
        let source = w::SIZE::with(frame.size.x.cast_signed(), frame.size.y.cast_signed());
        let target = w::SIZE::with(size.x.cast_signed(), size.y.cast_signed());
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
        dc.StretchBlt(
            w::POINT::default(),
            target,
            &mem,
            w::POINT::default(),
            source,
            co::ROP::SRCCOPY,
        )?;
        if first.replace(false) {
            let _ = timing.drawn.set(start.elapsed());
            info!(elapsed=?start.elapsed(),?size,"First CPU painting drawn");
        }
        Ok(())
    });
    let tick = wnd.clone();
    let signal = signal.clone();
    wnd.on().wm_timer(1, move || {
        if signal.stop.load(Ordering::Acquire) || start.elapsed() >= LIMIT {
            tick.close();
        } else {
            let next = signal.area.lock().ok().and_then(|area| *area);
            if let Some(next) = next
                && next.size.min_element() > 0
                && area.replace(next) != next
            {
                place(tick.hwnd(), next)?;
            }
            tick.hwnd().InvalidateRect(None, false)?;
        }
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
