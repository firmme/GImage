//! Native Windows hit testing only for the Slint titlebar's safe blank regions.
use crate::{App, MainWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use std::{cell::Cell, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{HiDpi::GetDpiForWindow, Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass}, WindowsAndMessaging::*},
};
const SUBCLASS: usize = 0x47494341;
#[derive(Clone, Copy)]
struct Layout {
    x: f32, y: f32, w: f32, h: f32, text_w: f32, window_w: f32, logo: bool, active: bool,
}
impl Layout {
    fn contains(self, x: f32, y: f32, width: f32) -> bool {
        if !self.active || (width-self.window_w).abs()>2.0 || y<6.0 || y>=36.0 || x<6.0 || x>=width-6.0 { return false; }
        if self.logo && (8.0..42.0).contains(&x) { return true; }
        if x<self.x || x>=self.x+self.w || y<self.y || y>=self.y+self.h { return false; }
        // Preserve the actual centered text and its path hover tooltip.
        let text = self.text_w.max(0.0).min(self.w)+12.0;
        let center = self.x+self.w*0.5;
        x<center-text*0.5 || x>=center+text*0.5
    }
}
struct State { layout: Cell<Option<Layout>> }
pub(crate) fn install(ui: &MainWindow) {
    let state=Rc::new(State{layout:Cell::new(None)});
    let update=state.clone();
    ui.global::<App>().on_native_caption_layout(move |x,y,w,h,text_w,window_w,logo,active| {
        update.layout.set(Some(Layout{x,y,w,h,text_w,window_w,logo,active}));
    });
    let weak=ui.as_weak();
    let _=slint::spawn_local(async move {
        if let Some(ui)=weak.upgrade()
            && let Ok(window)=ui.window().winit_window().await
            && let Ok(handle)=window.window_handle()
            && let RawWindowHandle::Win32(handle)=handle.as_raw()
        {
            let hwnd=handle.hwnd.get() as HWND;
            let ptr=Rc::into_raw(state);
            if unsafe { SetWindowSubclass(hwnd,Some(callback),SUBCLASS,ptr as usize) }==0 {
                unsafe { drop(Rc::from_raw(ptr)); }
                return;
            }
            let app=ui.global::<App>();
            app.set_native_caption_refresh(app.get_native_caption_refresh().wrapping_add(1));
        }
    });
}
unsafe extern "system" fn callback(hwnd:HWND,msg:u32,w:WPARAM,l:LPARAM,id:usize,data:usize)->LRESULT {
    let raw=data as *const State;
    let state=unsafe { Rc::increment_strong_count(raw);Rc::from_raw(raw) };
    match msg {
        WM_SIZE|WM_DPICHANGED=>{state.layout.set(None);}
        WM_NCDESTROY=>{
            unsafe { RemoveWindowSubclass(hwnd,Some(callback),id);drop(Rc::from_raw(raw)); }
        }
        WM_NCHITTEST=>{
            let base=unsafe{DefSubclassProc(hwnd,msg,w,l)};
            if base==HTCLIENT as LRESULT && let Some(layout)=state.layout.get() {
                let dpi=unsafe{GetDpiForWindow(hwnd)};
                let mut client=RECT::default();
                let mut pt=POINT{x:(l as u16 as i16) as i32,y:((l>>16) as u16 as i16) as i32};
                if dpi!=0 && unsafe {GetClientRect(hwnd,&mut client)!=0 && ScreenToClient(hwnd,&mut pt)!=0} {
                    let scale=dpi as f32/96.0;
                    if layout.contains(pt.x as f32/scale,pt.y as f32/scale,(client.right-client.left) as f32/scale) {
                        return HTCAPTION as LRESULT;
                    }
                }
            }
            return base;
        }
        _=>{}
    }
    unsafe{DefSubclassProc(hwnd,msg,w,l)}
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn safe_regions_exclude_controls_edges_and_tooltip(){
        let l=Layout{x:300.0,y:4.0,w:600.0,h:32.0,text_w:100.0,window_w:1200.0,logo:true,active:true};
        assert!(l.contains(20.0,20.0,1200.0));
        assert!(l.contains(380.0,20.0,1200.0));
        assert!(l.contains(820.0,20.0,1200.0));
        assert!(!l.contains(600.0,20.0,1200.0));
        assert!(!l.contains(200.0,20.0,1200.0));
        assert!(!l.contains(380.0,2.0,1200.0));
        assert!(!l.contains(380.0,20.0,1000.0));
        assert!(!Layout{active:false,..l}.contains(380.0,20.0,1200.0));
    }
}
