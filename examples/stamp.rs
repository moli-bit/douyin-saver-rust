//! Embed the shared multi-size .ico into a temporary release executable.
use anyhow::{ensure, Context, Result};
use std::{io, os::windows::ffi::OsStrExt};
use windows_sys::Win32::System::LibraryLoader::{
    BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
};
fn main() -> Result<()> {
    let exe = std::env::args_os()
        .nth(1)
        .context("Specify the staged EXE")?;
    let name = exe.encode_wide().chain([0]).collect::<Vec<_>>();
    let ico = include_bytes!("../app.ico");
    ensure!(ico[..4] == [0, 0, 1, 0], "Invalid ICO");
    let n = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut group = ico[..6].to_vec();
    let mut images = vec![];
    for i in 0..n {
        let entry = &ico[6 + 16 * i..22 + 16 * i];
        let len = u32::from_le_bytes(entry[8..12].try_into()?) as usize;
        let pos = u32::from_le_bytes(entry[12..16].try_into()?) as usize;
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&((i + 1) as u16).to_le_bytes());
        images.push(&ico[pos..pos + len]);
    }
    unsafe {
        let handle = BeginUpdateResourceW(name.as_ptr(), 0);
        if handle.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let update = |kind: usize, id: usize, data: &[u8]| -> Result<()> {
            if UpdateResourceW(
                handle,
                kind as _,
                id as _,
                0,
                data.as_ptr().cast(),
                data.len() as u32,
            ) == 0
            {
                let err = io::Error::last_os_error();
                EndUpdateResourceW(handle, 1);
                return Err(err.into());
            }
            Ok(())
        };
        for (i, bytes) in images.iter().enumerate() {
            update(3, i + 1, bytes)?;
        }
        update(14, 1, &group)?;
        if EndUpdateResourceW(handle, 0) == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}
