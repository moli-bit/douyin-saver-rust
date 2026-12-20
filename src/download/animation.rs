//! Keep originals for stills. Encode GIF, animated WebP and APNG one frame at a time.
use super::{check, transfer};
use anyhow::{ensure, Context, Result};
use image::{
    codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder},
    AnimationDecoder, ImageFormat,
};
use std::{fs, io::Cursor, path::Path, sync::atomic::AtomicBool};

pub(super) fn write(
    bytes: &[u8],
    stage: &Path,
    name: &str,
    ffmpeg: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    let format = image::guess_format(bytes)?;
    let extension = match format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Png => "png",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        _ => anyhow::bail!("暂不支持此图片格式"),
    };
    let (width, height) =
        image::ImageReader::with_format(Cursor::new(bytes), format).into_dimensions()?;
    let pixels = u64::from(width) * u64::from(height);
    ensure!((1..=40_000_000).contains(&pixels), "图片尺寸超限");
    let reader = Cursor::new(bytes);
    let frames = match format {
        ImageFormat::Gif => Some(GifDecoder::new(reader)?.into_frames()),
        ImageFormat::Png => {
            let decoder = PngDecoder::new(reader)?;
            if decoder.is_apng()? {
                Some(decoder.apng()?.into_frames())
            } else {
                None
            }
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(reader)?;
            decoder.has_animation().then(|| decoder.into_frames())
        }
        _ => None,
    };
    if let Some(mut frames) = frames {
        let first = frames.next().context("图片没有有效画面")??;
        if let Some(second) = frames.next() {
            let tmp = tempfile::Builder::new().prefix(".ani-").tempdir_in(stage)?;
            let mut list = String::new();
            let mut count = 0;
            for frame in [Ok(first), second].into_iter().chain(frames) {
                check(cancel)?;
                count += 1u64;
                ensure!(
                    count <= 6000 && pixels * count <= 800_000_000,
                    "动图帧数或总尺寸超限"
                );
                let frame = frame?;
                let (num, den) = frame.delay().numer_denom_ms();
                let ms = if num == 0 {
                    100
                } else {
                    (f64::from(num) / f64::from(den)).round().clamp(1., 60000.) as u32
                };
                let buf = frame.into_buffer();
                let mut canvas = image::RgbaImage::from_pixel(
                    width + (width % 2),
                    height + (height % 2),
                    image::Rgba([255; 4]),
                );
                image::imageops::overlay(&mut canvas, &buf, 0, 0);
                canvas.save(tmp.path().join(format!("{count}.png")))?;
                list.push_str(&format!(
                    "file {count}.png\noption framerate 1000\nduration {}.{:03}\n",
                    ms / 1000,
                    ms % 1000
                ));
            }
            // The final file has no successor to mark its duration in the concat demuxer.
            list.push_str(&format!("file {count}.png\noption framerate 1000\n"));
            fs::write(tmp.path().join("frames.txt"), list)?;
            let mut cmd = transfer::ffmpeg(ffmpeg)?;
            cmd.current_dir(tmp.path()).args([
                "-protocol_whitelist",
                "file",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                "frames.txt",
                "-an",
                "-fps_mode",
                "vfr",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-threads",
                "2",
                "-preset",
                "veryfast",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-video_track_timescale",
                "1000",
                "-movflags",
                "+faststart",
                "out.mp4",
            ]);
            transfer::run(&mut cmd, cancel).context("转换动图失败")?;
            let out = tmp.path().join("out.mp4");
            ensure!(out.metadata()?.len() > 0, "动图未生成视频");
            fs::rename(out, stage.join(format!("{name}.mp4")))?;
            return Ok(());
        }
    } else {
        image::load_from_memory_with_format(bytes, format).context("图片损坏")?;
    }
    check(cancel)?;
    fs::write(stage.join(format!("{name}.{extension}")), bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::gif::GifEncoder, Delay, Frame, Rgba, RgbaImage};
    fn gif(count: u8) -> Vec<u8> {
        let mut data = Vec::new();
        let mut encoder = GifEncoder::new(&mut data);
        for index in 0..count {
            let buf = RgbaImage::from_pixel(55, 33, Rgba([100, index * 50, 30, 255]));
            encoder
                .encode_frame(Frame::from_parts(
                    buf,
                    0,
                    0,
                    Delay::from_numer_denom_ms(150, 1),
                ))
                .unwrap();
        }
        drop(encoder);
        data
    }

    #[test]
    fn keeps_original_still() {
        let tmp = tempfile::tempdir().unwrap();
        let bytes = gif(1);
        write(
            &bytes,
            tmp.path(),
            "图文",
            Path::new(""),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fs::read(tmp.path().join("图文.gif")).unwrap(), bytes);
    }

    #[test]
    #[ignore = "requires FFMPEG_EXE"]
    fn converts_odd_sized_gif() {
        let tmp = tempfile::tempdir().unwrap();
        let ffmpeg = std::env::var_os("FFMPEG_EXE").unwrap();
        write(
            &gif(3),
            tmp.path(),
            "动图",
            Path::new(&ffmpeg),
            &AtomicBool::new(false),
        )
        .unwrap();
        let data = fs::read(tmp.path().join("动图.mp4")).unwrap();
        assert_eq!(&data[4..8], b"ftyp");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
