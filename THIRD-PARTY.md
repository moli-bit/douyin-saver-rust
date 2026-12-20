# 第三方组件

本项目的学习分享及 Claude 使用声明仅适用于原创部分。下列组件的版权归各自权利人所有，适用各自的许可。

## FFmpeg

Windows x64 便携包使用 FFmpeg 9.0.2 essentials（Gyan 构建），以独立进程执行音视频合并、动图转换和预览帧提取。

- [FFmpeg 项目与源代码](https://ffmpeg.org/download.html) · [Windows 构建提供方](https://www.gyan.dev/ffmpeg/builds/)
- 文件为 `ffmpeg.exe`，构建参数包含 `--enable-gpl` 和 `--enable-version3`。随包提供 [GPL v3 正文](FFmpeg-GPLv3.txt)。
- 在解压目录运行 `.\ffmpeg.exe -version` 和 `.\ffmpeg.exe -buildconf` 可查阅具体版本与构建选项。

## LibVLC

播放器动态加载 VideoLAN 及贡献者提供的 LibVLC 3.0.24 Windows x64 运行库和部分插件。

- [VideoLAN.LibVLC.Windows 3.0.24](https://www.nuget.org/packages/VideoLAN.LibVLC.Windows/3.0.24) · [对应版本源码](https://download.videolan.org/pub/videolan/vlc/3.0.24/vlc-3.0.24.tar.xz)
- 组件信息及许可见便携包中的 `vlc/NOTICE.txt`、`vlc/COPYING.LIB.txt`、`vlc/COPYING.txt` 和 `vlc/VideoLAN.LibVLC.Windows.nuspec`。

## Rust 依赖与字体

桌面界面使用 eframe 和 egui，网络请求使用 reqwest，数据库访问使用 rusqlite。直接依赖见 [Cargo.toml](Cargo.toml)，具体版本见 [Cargo.lock](Cargo.lock)。Windows 发布包的 `Rust-NOTICES.txt` 汇总了本次构建的 Rust 依赖及字体许可信息。
