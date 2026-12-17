//! Optional AMD Display Library PMLog readings on x64. Resolve the installed
//! display driver's public API in System32 only. No vendor DLL is distributed.
//! See GPUOpen's ADLPMLogDataOutput and ADL_PMLOG_SENSORS definitions.
use super::Group;
use std::{
    ffi::c_void,
    mem::{size_of, transmute},
    ptr::null_mut,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

type Context = *mut c_void;
type Alloc = unsafe extern "C" fn(i32) -> *mut c_void;
type Create = unsafe extern "C" fn(Alloc, i32, *mut Context) -> i32;
type Destroy = unsafe extern "C" fn(Context) -> i32;
type Count = unsafe extern "C" fn(Context, *mut i32) -> i32;
type AdapterId = unsafe extern "C" fn(Context, i32, *mut i32) -> i32;
type Query = unsafe extern "C" fn(Context, i32, *mut Report) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Channel {
    supported: i32,
    value: i32,
}
#[repr(C)]
struct Report {
    size: i32,
    channels: [Channel; 256],
}

extern "C" {
    fn malloc(bytes: usize) -> *mut c_void;
}
unsafe extern "C" fn allocate(n: i32) -> *mut c_void {
    if n > 0 {
        malloc(n as usize)
    } else {
        null_mut()
    }
}

struct Module(HMODULE);
impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

pub(super) struct Reader {
    _module: Module,
    ctx: Context,
    close: Destroy,
    query: Query,
    count: Count,
    adapter_id: AdapterId,
}
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.ctx);
        }
    }
}
impl Reader {
    pub(super) fn open() -> Option<Self> {
        // All callbacks are resolved before creating a context. The module
        // outlives the context and is unloaded on every error path.
        unsafe {
            let dll = LoadLibraryExW(w!("atiadlxx.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if dll.is_null() {
                return None;
            }
            let module = Module(dll);
            let create: Create = transmute(GetProcAddress(
                dll,
                c"ADL2_Main_Control_Create".as_ptr().cast(),
            )?);
            let close: Destroy = transmute(GetProcAddress(
                dll,
                c"ADL2_Main_Control_Destroy".as_ptr().cast(),
            )?);
            let count: Count = transmute(GetProcAddress(
                dll,
                c"ADL2_Adapter_NumberOfAdapters_Get".as_ptr().cast(),
            )?);
            let adapter_id: AdapterId =
                transmute(GetProcAddress(dll, c"ADL2_Adapter_ID_Get".as_ptr().cast())?);
            let query: Query = transmute(GetProcAddress(
                dll,
                c"ADL2_New_QueryPMLogData_Get".as_ptr().cast(),
            )?);
            let mut ctx = null_mut();
            if create(allocate, 1, &mut ctx) != 0 || ctx.is_null() {
                return None;
            }
            Some(Self {
                _module: module,
                ctx,
                close,
                query,
                count,
                adapter_id,
            })
        }
    }

    pub(super) fn sample(&mut self) -> Vec<Group> {
        let mut n = 0;
        if unsafe { (self.count)(self.ctx, &mut n) } != 0 {
            return vec![];
        }
        let mut groups = vec![];
        let mut seen = std::collections::HashSet::new();
        for i in 0..n.min(32) {
            // Several display controllers can share a physical adapter.
            let mut id = 0;
            if unsafe { (self.adapter_id)(self.ctx, i, &mut id) } != 0
                || id == 0
                || seen.contains(&id)
            {
                continue;
            }
            let mut report = Report {
                size: size_of::<Report>() as i32,
                channels: [Channel::default(); 256],
            };
            if unsafe { (self.query)(self.ctx, i, &mut report) } != 0 {
                continue;
            }
            seen.insert(id);
            let mut cpu = Group::new(&format!("adl/{id}/cpu"), "CPU · AMD ADL", "Cpu");
            let mut gpu = Group::new(
                &format!("adl/{id}/gpu"),
                &format!("AMD ADL · 适配器 {i}"),
                "Gpu",
            );
            for (id, kind, name) in [
                (32, "Temperature", "CPU Temperature"),
                (34, "Clock", "CPU Clock"),
                (28, "Temperature", "Graphics Temperature"),
                (29, "Temperature", "SoC Temperature"),
                (27, "Temperature", "GPU Hot Spot"),
                (9, "Temperature", "显存温度"),
                (1, "Clock", "GPU Core"),
                (2, "Clock", "GPU Memory"),
                (19, "Load", "GPU Core"),
                (23, "Power", "ASIC Power"),
            ] {
                let sensor = report.channels[id];
                if sensor.supported == 0 || sensor.value < 0 {
                    continue;
                }
                if kind == "Temperature" && !(1..150).contains(&sensor.value) {
                    continue;
                }
                if kind == "Load" && sensor.value > 100 {
                    continue;
                }
                let group = if matches!(id, 32 | 34) {
                    &mut cpu
                } else {
                    &mut gpu
                };
                group.add(&id.to_string(), kind, name, sensor.value as f64);
            }
            groups.extend([cpu, gpu].into_iter().filter(|g| !g.items.is_empty()));
        }
        groups
    }
}
