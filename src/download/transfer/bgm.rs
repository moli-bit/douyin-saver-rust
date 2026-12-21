//! A single audio-only sidecar shared by every page of an album.
use super::{check, client, content_range, ffmpeg, links, run, Info, Transfer};
use anyhow::{bail, ensure, Context, Result};
use reqwest::header::CONTENT_RANGE;
use std::{
    io::{Read, Write},
    os::windows::fs::MetadataExt,
    path::Path,
    sync::atomic::AtomicBool,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const MAX_AUDIO: u64 = 64 * 1024 * 1024;

/// Write BGM.m4a only after the entire track is decoded and encoded successfully.
/// The caller owns the staging directory. Never replace an existing track.
pub fn save_bgm(info: &Info, dir: &Path, ffmpeg: &Path, cancel: &AtomicBool) -> Result<()> {
    check(cancel)?;
    let music = info
        .music
        .as_ref()
        .context("未获取到公开的图文背景音乐地址")?;
    ensure!(
        dir.is_absolute()
            && dir.is_dir()
            && dir.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "背景音乐暂存目录无效"
    );
    let target = dir.join("BGM.m4a");
    ensure!(!target.try_exists()?, "已有背景音乐文件");
    let job = Transfer {
        http: client(20)?,
        info,
        ffmpeg,
        cancel,
    };
    let mut error = anyhow::anyhow!("未获取到公开的图文背景音乐地址");
    for url in &music.urls {
        check(cancel)?;
        let result = (|| {
            let response = job.media_response(url, None, links::music_url)?;
            let mut size = response.content_length();
            match response.status().as_u16() {
                200 => (),
                206 => {
                    let range = response
                        .headers()
                        .get(CONTENT_RANGE)
                        .and_then(|h| h.to_str().ok())
                        .unwrap_or_default();
                    let (end, total) =
                        content_range(range, 0, size).context("背景音乐分段范围无效")?;
                    ensure!(end == total, "背景音乐未完整下载");
                    size = Some(total);
                }
                code => bail!("背景音乐下载失败 (HTTP {code})"),
            }
            normalize(response, size, dir, ffmpeg, music.clip_ms, cancel)
        })();
        match result {
            Ok(track) => {
                check(cancel)?;
                track
                    .persist_noclobber(&target)
                    .context("保存背景音乐失败")?;
                return Ok(());
            }
            Err(e) => error = e,
        }
    }
    check(cancel)?;
    Err(error)
}

fn normalize(
    mut input: impl Read,
    size: Option<u64>,
    dir: &Path,
    program: &Path,
    clip_ms: Option<(u64, u64)>,
    cancel: &AtomicBool,
) -> Result<tempfile::TempPath> {
    ensure!(size.is_none_or(|n| n <= MAX_AUDIO), "背景音乐文件过大");
    let mut header = [0u8; 8];
    input
        .read_exact(&mut header)
        .context("背景音乐文件不完整")?;
    // URLs may have no extension. Force a local audio/container demuxer and
    // never let an HTML response or playlist trigger further file/network I/O.
    let format = if &header[4..8] == b"ftyp" {
        "mov"
    } else if header[0] == 0xff && header[1] & 0xf6 == 0xf0 {
        "aac"
    } else if header.starts_with(b"ID3") || (header[0] == 0xff && header[1] & 0xe0 == 0xe0) {
        "mp3"
    } else {
        bail!("未收到有效的背景音乐")
    };
    let mut source = tempfile::NamedTempFile::new_in(dir)?;
    source.write_all(&header)?;
    let mut bytes = header.len() as u64;
    let mut buf = vec![0u8; 131072];
    loop {
        check(cancel)?;
        let n = input.read(&mut buf).context("背景音乐下载中断")?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        ensure!(bytes <= MAX_AUDIO, "背景音乐文件过大");
        source.write_all(&buf[..n])?;
    }
    ensure!(size.is_none_or(|n| bytes == n), "背景音乐文件不完整");
    let source = source.into_temp_path();
    let track = tempfile::NamedTempFile::new_in(dir)?.into_temp_path();
    let mut cmd = ffmpeg(program)?;
    cmd.args([
        "-y",
        "-abort_on",
        "empty_output",
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-i",
    ])
    .arg(&source);
    if let Some((start, end)) = clip_ms {
        cmd.args([
            "-ss",
            &format!("{start}ms"),
            "-t",
            &format!("{}ms", end - start),
        ]);
    }
    cmd.args([
        "-map",
        "0:a:0",
        "-vn",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
        "-f",
        "ipod",
    ])
    .arg(&track);
    run(&mut cmd, cancel).context("无法解码或保存图文背景音乐")?;
    ensure!(track.metadata()?.len() > 0, "背景音乐文件为空");
    Ok(track)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn invalid_short_oversized_and_cancelled_audio_leave_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let fake = b"ID3not-real";
        for (body, length, stop) in [
            (&b"#EXTM3U\n"[..], None, false),
            (fake, Some(100), false),
            (fake, Some(MAX_AUDIO + 1), false),
            (fake, None, true),
        ] {
            let err = normalize(
                body,
                length,
                dir,
                Path::new(""),
                None,
                &AtomicBool::new(stop),
            )
            .unwrap_err();
            assert!(!err.to_string().contains("ffmpeg"));
            assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        }
    }

    #[test]
    #[ignore = "requires FFMPEG_EXE"]
    fn local_track_is_clipped_and_video_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let program = std::env::var_os("FFMPEG_EXE").unwrap();
        let program = Path::new(&program);
        let stop = AtomicBool::new(false);
        let src = dir.join("source.mp4");
        let mut cmd = ffmpeg(program).unwrap();
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "color=s=32x32:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ])
        .arg(&src);
        run(&mut cmd, &stop).unwrap();
        let input = fs::File::open(src).unwrap();
        let track = normalize(input, None, dir, program, Some((250, 750)), &stop).unwrap();
        let out = fs::read(track).unwrap();
        assert_eq!(&out[4..8], b"ftyp");
        assert!(out.windows(4).any(|w| w == b"soun"));
        assert!(!out.windows(4).any(|w| w == b"vide"));
        let mvhd = out.windows(4).position(|w| w == b"mvhd").unwrap();
        let field =
            |offset| u32::from_be_bytes(out[mvhd + offset..mvhd + offset + 4].try_into().unwrap());
        let ms = (1000 * field(20)) / field(16);
        assert!((490..=510).contains(&ms), "{ms}ms");
    }
}
