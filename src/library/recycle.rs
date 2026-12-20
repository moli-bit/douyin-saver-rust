//! IFileOperation with a per-item IFileOperationProgressSink. Abort if Windows
//! proposes a permanent delete or the file changes before PreDeleteItem.
use super::*;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use windows_sys::core::GUID;
use windows_sys::Win32::{
    Foundation::{E_ABORT, E_NOINTERFACE, E_POINTER},
    Storage::FileSystem::GetDriveTypeW,
    System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    },
    UI::Shell::{
        FileOperation, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
        TSF_DELETE_RECYCLE_IF_POSSIBLE,
    },
};

const FLAGS: u32 = FOFX_RECYCLEONDELETE
    | FOFX_EARLYFAILURE
    | FOF_ALLOWUNDO
    | FOF_NOCONFIRMATION
    | FOF_NOERRORUI
    | FOF_SILENT
    | FOF_WANTNUKEWARNING;
const IID_FILE: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_SINK: GUID = GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
type Ptr = *mut c_void;
type This = *const Guard;

#[repr(C)]
struct Guard {
    vtable: &'static SinkVTable,
    path: PathBuf,
    before: Snapshot,
    recycled: AtomicBool,
}

unsafe extern "system" fn query(this: This, iid: *const GUID, result: *mut Ptr) -> i32 {
    if iid.is_null() || result.is_null() {
        return E_POINTER;
    }
    *result = null_mut();
    let g = *iid;
    if ![IID_UNKNOWN, IID_SINK]
        .iter()
        .any(|i| (i.data1, i.data2, i.data3, i.data4) == (g.data1, g.data2, g.data3, g.data4))
    {
        return E_NOINTERFACE;
    }
    add_ref(this);
    *result = this.cast_mut().cast();
    0
}
unsafe extern "system" fn add_ref(this: This) -> u32 {
    Arc::increment_strong_count(this);
    2
}
unsafe extern "system" fn release(this: This) -> u32 {
    Arc::decrement_strong_count(this);
    1
}
unsafe extern "system" fn before(this: This, flags: u32, _item: Ptr) -> i32 {
    if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE as u32 != 0
        && std::panic::catch_unwind(|| {
            let guard = &*this;
            snapshot(&guard.path).is_ok_and(|s| s == guard.before)
        })
        .unwrap_or(false)
    {
        0
    } else {
        E_ABORT
    }
}
unsafe extern "system" fn after(
    this: This,
    _flags: u32,
    _item: Ptr,
    status: i32,
    recycled: Ptr,
) -> i32 {
    (*this)
        .recycled
        .store(status >= 0 && !recycled.is_null(), Ordering::Release);
    0
}

// Each slot in the sink has the native calling convention, including unused notifications.
macro_rules! sink_table {
    ($($name:ident($($arg:ident:$kind:ty),*)),* $(,)?)=>{
        $(unsafe extern "system" fn $name(_:This,$($arg:$kind),*)->i32 {0})*
    };
}
sink_table! {
    noop(), finish(_r:i32), pre(_f:u32,_p:Ptr,_n:Ptr), post(_f:u32,_p:Ptr,_n:Ptr,_h:i32,_o:Ptr),
    pre_move(_f:u32,_p:Ptr,_d:Ptr,_n:Ptr), post_move(_f:u32,_p:Ptr,_d:Ptr,_n:Ptr,_h:i32,_o:Ptr),
    post_new(_f:u32,_p:Ptr,_n:Ptr,_t:Ptr,_a:u32,_h:i32,_o:Ptr), progress(_done:u32,_total:u32),
}
#[repr(C)]
struct SinkVTable {
    query: unsafe extern "system" fn(This, *const GUID, *mut Ptr) -> i32,
    add_ref: unsafe extern "system" fn(This) -> u32,
    release: unsafe extern "system" fn(This) -> u32,
    start: unsafe extern "system" fn(This) -> i32,
    finish: unsafe extern "system" fn(This, i32) -> i32,
    pre_rename: unsafe extern "system" fn(This, u32, Ptr, Ptr) -> i32,
    post_rename: unsafe extern "system" fn(This, u32, Ptr, Ptr, i32, Ptr) -> i32,
    pre_move: unsafe extern "system" fn(This, u32, Ptr, Ptr, Ptr) -> i32,
    post_move: unsafe extern "system" fn(This, u32, Ptr, Ptr, Ptr, i32, Ptr) -> i32,
    pre_copy: unsafe extern "system" fn(This, u32, Ptr, Ptr, Ptr) -> i32,
    post_copy: unsafe extern "system" fn(This, u32, Ptr, Ptr, Ptr, i32, Ptr) -> i32,
    pre_delete: unsafe extern "system" fn(This, u32, Ptr) -> i32,
    post_delete: unsafe extern "system" fn(This, u32, Ptr, i32, Ptr) -> i32,
    pre_new: unsafe extern "system" fn(This, u32, Ptr, Ptr) -> i32,
    post_new: unsafe extern "system" fn(This, u32, Ptr, Ptr, Ptr, u32, i32, Ptr) -> i32,
    progress: unsafe extern "system" fn(This, u32, u32) -> i32,
    timers: [unsafe extern "system" fn(This) -> i32; 3],
}
static CALLBACKS: SinkVTable = SinkVTable {
    query,
    add_ref,
    release,
    start: noop,
    finish,
    pre_rename: pre,
    post_rename: post,
    pre_move,
    post_move,
    pre_copy: pre_move,
    post_copy: post_move,
    pre_delete: before,
    post_delete: after,
    pre_new: pre,
    post_new,
    progress,
    timers: [noop; 3],
};

#[repr(C)]
struct OperationVTable {
    _unknown_and_advise: [usize; 5],
    set_flags: unsafe extern "system" fn(Ptr, u32) -> i32,
    _settings_and_other_actions: [usize; 12],
    delete_item: unsafe extern "system" fn(Ptr, Ptr, This) -> i32,
    _delete_items_and_new_item: [usize; 2],
    perform: unsafe extern "system" fn(Ptr) -> i32,
    aborted: unsafe extern "system" fn(Ptr, *mut i32) -> i32,
}
#[repr(C)]
struct UnknownVTable {
    _query_and_add: [usize; 2],
    release: unsafe extern "system" fn(Ptr) -> u32,
}
struct Object(Ptr);
impl Drop for Object {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let table = *self.0.cast::<*const UnknownVTable>();
                ((*table).release)(self.0);
            }
        }
    }
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
fn check(status: i32) -> Result<()> {
    ensure!(
        status >= 0,
        "无法安全移入回收站，请检查文件占用和磁盘设置 (0x{status:08X})"
    );
    Ok(())
}

pub(super) fn recycle(path: &Path, original: &Snapshot) -> Result<()> {
    let target = Arc::new(Guard {
        vtable: &CALLBACKS,
        path: path.to_owned(),
        before: original.clone(),
        recycled: AtomicBool::new(false),
    });
    std::thread::Builder::new()
        .name("recycle".into())
        .spawn(move || run(target))?
        .join()
        .map_err(|_| anyhow::anyhow!("回收站操作中断"))?
}

fn run(guard: Arc<Guard>) -> Result<()> {
    let path = guard
        .path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let path = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&path);
    ensure!(
        path.len() > 3 && path[1] == 58 && [47u16, 92].contains(&path[2]),
        "仅支持本地磁盘回收站"
    );
    let drive = [path[0], 58, 92, 0];
    unsafe {
        ensure!(
            GetDriveTypeW(drive.as_ptr()) == 3,
            "此位置不支持安全回收，未执行删除"
        );
        check(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32))?;
        let _apt = Apartment;
        let mut item = Object(null_mut());
        let mut op = Object(null_mut());
        check(CoCreateInstance(
            &FileOperation,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_FILE,
            &mut op.0,
        ))?;
        check(SHCreateItemFromParsingName(
            path.as_ptr(),
            null_mut(),
            &IID_ITEM,
            &mut item.0,
        ))?;
        ensure!(!op.0.is_null() && !item.0.is_null(), "回收站服务不可用");
        let table = &**op.0.cast::<*const OperationVTable>();
        check((table.set_flags)(op.0, FLAGS))?;
        check((table.delete_item)(op.0, item.0, Arc::as_ptr(&guard)))?;
        check((table.perform)(op.0))?;
        let mut aborted = 0;
        check((table.aborted)(op.0, &mut aborted))?;
        ensure!(
            aborted == 0 && guard.recycled.load(Ordering::Acquire),
            "系统未完成回收，请检查回收站设置"
        );
    }
    Ok(())
}
