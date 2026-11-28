//! rscaps CLI — engine caption (caption-core) tanpa browser.
//!
//! Fase 1: `templates` (katalog), `convert` (SRT/VTT), `frames` (render frame
//! SVG/PNG headless). Fase berikutnya: `render` (burn-in video) dan `serve`
//! (API localhost).
//!
//! Semua logika caption lewat caption-core (satu titik) — CLI ini hanya
//! orkestrasi I/O: baca subtitle, panggil `templates::render`, tulis file.

use std::path::{Path, PathBuf};
use std::time::Instant;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

mod backend;
mod doc;
mod fframes_engine;
mod fonts;
mod images;
mod render;
mod server;

use backend::{CaptionBackend, EncodeBackend};
use caption_core::CaptionDocument;
use fframes::{FFramesContext, FFramesMode, TimeBase, VideoSize};
use fonts::CliFontSource;
use render::{RenderVideoOpts, render_video, tool_bin};

#[derive(Parser)]
#[command(
    name = "rscaps",
    version,
    about = "rscaps — headless caption engine (caption-core)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Daftar template (dari katalog caption-core)
    Templates,
    /// Konversi file subtitle antar format (.srt / .vtt)
    Convert {
        /// File input (.srt atau .vtt)
        input: PathBuf,
        /// Format output: srt | vtt
        #[arg(long)]
        to: String,
        /// File output (default: ganti ekstensi input)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Render frame caption (SVG atau PNG) — tanpa video, transparan
    Frames {
        /// File subtitle (.srt / .vtt)
        #[arg(long)]
        srt: PathBuf,
        /// Id template (lihat `rscaps templates`)
        #[arg(long)]
        template: String,
        /// Folder output
        #[arg(long, default_value = "out")]
        out: PathBuf,
        /// Ukuran canvas / video: <lebar>x<tinggi> (mis. 1080x1920)
        #[arg(long, default_value = "1920x1080")]
        size: String,
        /// Frame per detik
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Format output: svg | png
        #[arg(long, default_value = "svg")]
        format: String,
        /// Patch params (JSON object) — contoh: '{"font_size":64,"v_offset":0.8}'
        #[arg(long)]
        params: Option<PathBuf>,
        /// Frame awal (inklusif)
        #[arg(long)]
        from: Option<u32>,
        /// Frame akhir (eksklusif)
        #[arg(long)]
        to: Option<u32>,
        /// Folder font tambahan selain font sistem (default: studio/tplfonts/ttf kalau ada)
        #[arg(long)]
        fonts: Option<PathBuf>,
        /// Mesin raster caption: auto | tiny-skia | skia-gpu | skia-cpu
        #[arg(short = 'c', long = "cap", default_value = "auto")]
        cap: String,
        /// Alias lama (deprecated): cpu | skia | fframes
        #[arg(long, hide = true)]
        engine: Option<String>,
    },
    /// Burn-in caption ke video → mp4 (frame caption-core + overlay ffmpeg)
    Render {
        /// Video input
        #[arg(long)]
        video: PathBuf,
        /// File subtitle (.srt / .vtt)
        #[arg(long)]
        srt: PathBuf,
        /// Id template (lihat `rscaps templates`)
        #[arg(long)]
        template: String,
        /// File output (.mp4)
        #[arg(long)]
        out: PathBuf,
        /// Patch params (JSON object)
        #[arg(long)]
        params: Option<PathBuf>,
        /// Folder font tambahan
        #[arg(long)]
        fonts: Option<PathBuf>,
        /// Folder berisi ffmpeg/ffprobe (atau env RSCAPS_FFMPEG_DIR / PATH)
        #[arg(long)]
        ffmpeg_dir: Option<PathBuf>,
        /// x264 CRF (lebih kecil = lebih bagus, biasanya 17–23)
        #[arg(long, default_value_t = 18)]
        crf: u32,
        /// x264 preset
        #[arg(long, default_value = "medium")]
        preset: String,
        /// Mesin raster caption: auto | tiny-skia | skia-gpu | skia-cpu | fframes | fframes-pipeline
        #[arg(short = 'c', long = "cap", default_value = "auto")]
        cap: String,
        /// Encoder video: auto | cpu | nvenc | qsv | amf | vaapi | videotoolbox
        #[arg(short = 'e', long = "enc", default_value = "auto")]
        enc: String,
        /// Alias lama (deprecated): cpu | skia | fframes | fframes-pipeline
        #[arg(long, hide = true)]
        engine: Option<String>,
        /// Alias lama (deprecated): sama dengan --enc <encoder>
        #[arg(long, hide = true)]
        hw_encode: bool,
        /// Nama encoder lama untuk --hw-encode
        #[arg(long, hide = true, default_value = "h264_nvenc")]
        hw_encoder: String,
        /// Decode dengan -hwaccel <auto|cuda|d3d11va|vaapi|qsv> (default: CPU)
        #[arg(long)]
        hwaccel: Option<String>,
    },
    /// Transkripsi audio native (whisper-spike in-process)
    Transcribe {
        /// File audio/video (didecode ffmpeg)
        audio: PathBuf,
        /// Model: tiny | base | small | medium | large | turbo
        #[arg(long, default_value = "base")]
        model: String,
        /// Quantization: q8 | q4 | q4f16 | int8 | uint8 | fp16 | fp32 | bnb4
        #[arg(long, default_value = "q8")]
        quant: String,
        /// Bahasa (kode ISO, mis. en/id) atau auto
        #[arg(long, default_value = "auto")]
        lang: String,
        /// Backend ASR: auto | cpu | cuda | dml | vulkan | boost
        #[arg(short = 'a', long = "asr", default_value = "auto")]
        asr: String,
        /// Folder berisi ffmpeg/ffprobe (atau PATH)
        #[arg(long)]
        ffmpeg_dir: Option<PathBuf>,
        /// Tulis hasil JSON ke file (default: stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// API server localhost (job render + progress)
    Serve {
        /// Alamat bind
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// Port
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Templates => cmd_templates(),
        Cmd::Convert { input, to, out } => cmd_convert(&input, &to, out.as_deref()),
        Cmd::Frames {
            srt,
            template,
            out,
            size,
            fps,
            format,
            params,
            from,
            to,
            fonts,
            cap,
            engine,
        } => cmd_frames(CmdFramesArgs {
            srt: &srt,
            template: &template,
            out: &out,
            size: &size,
            fps,
            format: &format,
            params: params.as_deref(),
            from,
            to,
            fonts: fonts.as_deref(),
            cap: &cap,
            legacy_engine: engine.as_deref(),
        }),
        Cmd::Render {
            video,
            srt,
            template,
            out,
            params,
            fonts,
            ffmpeg_dir,
            crf,
            preset,
            cap,
            enc,
            engine,
            hw_encode,
            hw_encoder,
            hwaccel,
        } => cmd_render(CmdRenderArgs {
            video: &video,
            srt: &srt,
            template: &template,
            out: &out,
            params: params.as_deref(),
            fonts: fonts.as_deref(),
            ffmpeg_dir: ffmpeg_dir.as_deref(),
            crf,
            preset: &preset,
            cap: &cap,
            enc: &enc,
            legacy_engine: engine.as_deref(),
            legacy_hw_encode: hw_encode,
            legacy_hw_encoder: &hw_encoder,
            hwaccel: hwaccel.as_deref(),
        }),
        Cmd::Transcribe {
            audio,
            model,
            quant,
            lang,
            asr,
            ffmpeg_dir,
            out,
        } => cmd_transcribe(CmdTranscribeArgs {
            audio: &audio,
            model: &model,
            quant: &quant,
            lang: &lang,
            asr: &asr,
            ffmpeg_dir: ffmpeg_dir.as_deref(),
            out: out.as_deref(),
        }),
        Cmd::Serve { bind, port } => cmd_serve(&bind, port),
    }
}

// ── templates ──────────────────────────────────────────────────────────────

fn cmd_templates() -> Result<()> {
    let raw = caption_core::template_catalog_json();
    let list: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
    for t in &list {
        let id = t["id"].as_str().unwrap_or("?");
        let label = t["label"].as_str().unwrap_or("");
        let category = t["category"].as_str().unwrap_or("");
        println!("{id:<12} {label:<18} {category}");
    }
    println!("({} template)", list.len());
    Ok(())
}

// ── convert ────────────────────────────────────────────────────────────────

fn cmd_convert(input: &Path, to: &str, out: Option<&Path>) -> Result<()> {
    let from = doc::ext_format(input)?;
    let to = to.to_lowercase();
    if to != "srt" && to != "vtt" {
        bail!("format output harus srt atau vtt (didapat: {to})");
    }
    let text =
        std::fs::read_to_string(input).with_context(|| format!("baca {}", input.display()))?;
    let cues_json = caption_core::parse_subtitle_json(&text, &from)
        .map_err(|err| anyhow::anyhow!("parse subtitle: {err}"))?;
    let parsed: serde_json::Value = serde_json::from_str(&cues_json)?;
    let out_path = match out {
        Some(p) => p.to_path_buf(),
        None => input.with_extension(&to),
    };
    let formatted = caption_core::format_subtitle_json(&parsed["cues"].to_string(), to.as_str())
        .map_err(|err| anyhow::anyhow!("format subtitle: {err}"))?;
    std::fs::write(&out_path, formatted)
        .with_context(|| format!("tulis {}", out_path.display()))?;
    println!(
        "{} → {} ({} cue)",
        input.display(),
        out_path.display(),
        parsed["cues"].as_array().map_or(0, |c| c.len())
    );
    Ok(())
}

// ── frames ─────────────────────────────────────────────────────────────────

struct CmdFramesArgs<'a> {
    cap: &'a str,
    legacy_engine: Option<&'a str>,
    srt: &'a Path,
    template: &'a str,
    out: &'a Path,
    size: &'a str,
    fps: u32,
    format: &'a str,
    params: Option<&'a Path>,
    from: Option<u32>,
    to: Option<u32>,
    fonts: Option<&'a Path>,
}

fn cmd_frames(args: CmdFramesArgs<'_>) -> Result<()> {
    let t0 = Instant::now();
    let cap = CaptionBackend::parse(args.legacy_engine.unwrap_or(args.cap))?.resolve()?;
    if matches!(
        cap,
        CaptionBackend::Fframes | CaptionBackend::FframesPipeline
    ) {
        bail!(
            "caption backend fframes hanya untuk `render` (burn-in), bukan `frames` — pakai --cap cpu atau skia-cpu"
        );
    }
    let engine = cap.engine_arg();
    crate::fonts::init_font_debug_logger();
    let format = args.format.to_lowercase();
    if format != "svg" && format != "png" {
        bail!("format harus svg atau png (didapat: {})", args.format);
    }
    let (width, height) = doc::parse_size(args.size)?;
    let fps = args.fps.max(1);

    // ── Dokumen: lewat API caption-core (satu sumber kebenaran) ────────────
    let doc: CaptionDocument = doc::build_document(args.srt, args.template, args.params, None)?;
    let duration_frames = doc.duration_frames;

    // ── Range frame ────────────────────────────────────────────────────────
    let from_f = args.from.unwrap_or(0).min(duration_frames);
    let to_f = args.to.unwrap_or(duration_frames).min(duration_frames);
    if from_f >= to_f {
        bail!("range frame kosong ({from_f}..{to_f} dari {duration_frames})");
    }

    std::fs::create_dir_all(args.out)
        .with_context(|| format!("buat folder {}", args.out.display()))?;

    // ── Font: satu sumber dengan studio web (fontManifest.json) — urutan
    // file identik = fallback glif usvgr identik (paritas non-latin). ─────
    let mut font_source = CliFontSource::new();
    font_source.load_manifest(Path::new(fonts::MANIFEST_RELPATH));
    if std::env::var("RSCAPS_LOAD_SYSTEM_FONTS").as_deref() == Ok("1") {
        font_source.load_system();
    }
    if let Some(dir) = args.fonts {
        if dir.is_dir() {
            font_source.load_dir(dir);
        }
    }
    // ── Konteks render (engine membaca ukuran dari sini) ───────────────────
    let ctx = FFramesContext {
        time_base: TimeBase {
            fps: fps as usize,
            sample_rate: 48000,
        },
        current_video_size: VideoSize {
            width: width as usize,
            height: height as usize,
        },
        duration_in_frames: duration_frames as usize,
        mode: FFramesMode::Renderer,
        scenes: None,
        media_source: None,
        font_source: Some(&font_source),
        abort_signal: None,
    };
    // SvgrCache::none(): LRU/layer cache svgr 0.50.1 tidak sound (pixmap
    // kapasitas-exact bisa meracuni PixmapPool → set_len over-capacity →
    // korupsi heap). Lihat svgr-wasm/src/lib.rs untuk detail.
    let mut cache = svgr::SvgrCache::none();
    let pool = svgr::PixmapPool::new();
    // Engine skia: backend + font-DB dibuat SEKALI, dipakai ulang tiap frame.
    let skia_backend = if cap.is_skia() {
        Some(match cap {
            CaptionBackend::SkiaGpu => backend::SkiaBackend::new_gpu(
                width as u32,
                height as u32,
                font_source.database(),
            )?,
            CaptionBackend::SkiaCpu => backend::SkiaBackend::new_cpu(
                width as u32,
                height as u32,
                font_source.database(),
            )?,
            _ => unreachable!("cap.is_skia() sudah menyaring backend"),
        })
    } else {
        None
    };
    // Renderer bertahan antar frame (surface GPU tidak dibuat-buang).
    let mut skia_ren = skia_backend.as_ref().map(|b| b.make_renderer());
    #[cfg(feature = "wgpu-lyon")]
    let mut wgpu_backend = if cap.is_wgpu() {
        Some(caption_wgpu::WgpuLyonRenderer::with_fontdb(
            width as u32,
            height as u32,
            font_source.database(),
        )?)
    } else {
        None
    };
    #[cfg(not(feature = "wgpu-lyon"))]
    if cap.is_wgpu() {
        anyhow::bail!(
            "caption backend wgpu-lyon butuh build ulang: cargo build -p rscaps-cli --features wgpu-lyon"
        );
    }

    // ── Render ─────────────────────────────────────────────────────────────
    let mut written = 0usize;
    let mut empty = 0usize;
    for f in from_f..to_f {
        let now_ms = (f as f32) * 1000.0 / (fps as f32);
        let svg = match caption_core::templates::render(&doc.template, &doc, now_ms, &ctx) {
            Some(svg) => svg,
            None => {
                // Template tak dikenal sudah dicek di atas; None = tak render.
                empty += 1;
                continue;
            }
        };
        let s = svg.to_string();
        if s.is_empty() {
            empty += 1;
            continue; // tidak ada yang tampil di frame ini
        }
        let name = format!("frame_{f:06}");
        match format.as_str() {
            "svg" => {
                let path = args.out.join(format!("{name}.svg"));
                std::fs::write(&path, &s).with_context(|| format!("tulis {}", path.display()))?;
            }
            "png" => {
                if cap.is_wgpu() {
                    #[cfg(feature = "wgpu-lyon")]
                    {
                        crate::images::ensure_svg_images(&s);
                        let images = crate::images::snapshot();
                        let rgba = wgpu_backend
                            .as_mut()
                            .context("renderer wgpu hilang — bug internal")?
                            .render_svg_with_images(&s, &images)
                            .with_context(|| format!("raster wgpu {name}"))?;
                        let mut pixmap = svgr::tiny_skia::Pixmap::new(width, height)
                            .context("alokasi pixmap wgpu")?;
                        pixmap.data_mut().copy_from_slice(&rgba);
                        let bytes = pixmap.encode_png().context("encode png wgpu")?;
                        std::fs::write(args.out.join(format!("{name}.png")), bytes)
                            .with_context(|| format!("tulis {name}.png"))?;
                    }
                    #[cfg(not(feature = "wgpu-lyon"))]
                    anyhow::bail!("caption backend wgpu-lyon belum ada di build ini");
                } else if cap.is_skia() {
                    let bytes = skia_ren
                        .as_mut()
                        .context("renderer skia hilang — bug internal")?
                        .render_frame_png(&s, width as u32, height as u32)
                        .with_context(|| format!("raster {name}"))?;
                    std::fs::write(args.out.join(format!("{name}.png")), bytes).with_context(
                        || format!("tulis {}", args.out.join(format!("{name}.png")).display()),
                    )?;
                } else {
                    let t_r = std::time::Instant::now();
                    // Gambar data: URL (mask iris, upload user) — decode-once
                    // lalu ikut ke Options.image_data (kontrak svgr-wasm).
                    crate::images::ensure_svg_images(&s);
                    let images = crate::images::snapshot();
                    let pixmap = render_png(
                        &s,
                        width,
                        height,
                        &images,
                        font_source.database(),
                        &mut cache,
                        &pool,
                        engine,
                    )
                    .with_context(|| format!("raster {name}"))?;
                    let render_us = t_r.elapsed().as_micros();
                    let bytes = pixmap
                        .encode_png()
                        .with_context(|| format!("encode {name}.png"))?;
                    if std::env::var_os("RSCAPS_DEBUG_TIMING").is_some() {
                        eprintln!(
                            "timing {name}: render={render_us}us encode={}us",
                            t_r.elapsed().as_micros() - render_us
                        );
                    }
                    std::fs::write(args.out.join(format!("{name}.png")), bytes)?;
                }
            }
            other => anyhow::bail!("format tidak dikenal: {other} (pakai svg atau png)"),
        }
        written += 1;
        if written % 60 == 0 {
            eprint!("\r{written} frame…");
        }
    }
    eprintln!();
    println!(
        "selesai: {written} frame ({} kosong) → {} · {:?} · {}×{} {fps}fps {format}",
        empty,
        args.out.display(),
        t0.elapsed(),
        width,
        height
    );
    Ok(())
}

fn render_png(
    svg: &str,
    width: u32,
    height: u32,
    images: &std::collections::HashMap<String, std::sync::Arc<svgr::usvgr::PreloadedImageData>>,
    fontdb: &svgr::usvgr::fontdb::Database,
    cache: &mut svgr::SvgrCache,
    pool: &svgr::PixmapPool,
    engine: &str,
) -> Result<svgr::tiny_skia::Pixmap> {
    match engine {
        "fframes" | "fframes-pipeline" => anyhow::bail!(
            "engine {engine} hanya untuk `render` (burn-in), bukan `frames` — pakai --cap cpu atau skia-cpu"
        ),
        _ => {}
    }
    let mut backend = backend::TinySkiaBackend::new(fontdb, images, cache, pool);
    backend.render_pixmap(svg, width, height)
}

// ── render (burn-in) ───────────────────────────────────────────────────────

struct CmdTranscribeArgs<'a> {
    audio: &'a Path,
    model: &'a str,
    quant: &'a str,
    lang: &'a str,
    asr: &'a str,
    ffmpeg_dir: Option<&'a Path>,
    out: Option<&'a Path>,
}

fn cmd_transcribe(args: CmdTranscribeArgs<'_>) -> Result<()> {
    #[cfg(not(feature = "asr"))]
    {
        let _ = args;
        bail!("build ini tanpa feature `asr`; build dengan --features asr (atau asr-cuda/asr-directml/asr-webgpu)");
    }
    #[cfg(feature = "asr")]
    {
        let mode = match args.asr {
            "auto" => None,
            "cpu" => Some("off"),
            "cuda" => Some("cuda"),
            "dml" => Some("full"),
            "vulkan" => Some("vulkan"),
            "boost" => Some("cuda"),
            other => bail!("ASR backend tidak dikenal: {other}"),
        };
        unsafe {
            match mode {
                Some(mode) => std::env::set_var("RSCAPS_GPU_MODE", mode),
                None => std::env::remove_var("RSCAPS_GPU_MODE"),
            }
            if args.asr == "boost" {
                std::env::set_var("RSCAPS_GPU_BOOST", "1");
            } else {
                std::env::remove_var("RSCAPS_GPU_BOOST");
            }
        }

        let ffmpeg = tool_bin("ffmpeg", args.ffmpeg_dir)
            .map_err(|e| anyhow::anyhow!("ffmpeg: {e}"))?;
        let samples = whisper_spike::native::load_audio(args.audio, Some(&ffmpeg))
            .map_err(|e| anyhow::anyhow!("audio: {e}"))?;
        let dir = whisper_spike::policy::models_dir_for(args.model, args.quant)
            .join(whisper_spike::policy::model_dir(args.model, args.quant));
        let mut engine = whisper_spike::native::NativeEngine::load(args.model, &dir, args.quant)
            .map_err(|e| anyhow::anyhow!("model {dir:?}: {e}"))?;
        let (segments, text) = engine
            .transcribe_windows(&samples, args.lang, &mut |_f, _stage| {})
            .map_err(|e| anyhow::anyhow!("transkripsi: {e}"))?;
        let json = serde_json::json!({
            "text": text,
            "segments": segments.iter().map(|s| serde_json::json!({
                "start": s.start, "end": s.end, "text": s.text,
            })).collect::<Vec<_>>(),
        });
        let raw = serde_json::to_string_pretty(&json)?;
        if let Some(out) = args.out {
            std::fs::write(out, &raw)?;
            eprintln!("selesai → {} · {} segmen", out.display(), segments.len());
        } else {
            println!("{raw}");
        }
        Ok(())
    }
}

struct CmdRenderArgs<'a> {
    cap: &'a str,
    enc: &'a str,
    legacy_engine: Option<&'a str>,
    legacy_hw_encode: bool,
    legacy_hw_encoder: &'a str,
    hwaccel: Option<&'a str>,
    video: &'a Path,
    srt: &'a Path,
    template: &'a str,
    out: &'a Path,
    params: Option<&'a Path>,
    fonts: Option<&'a Path>,
    ffmpeg_dir: Option<&'a Path>,
    crf: u32,
    preset: &'a str,
}

fn cmd_render(args: CmdRenderArgs<'_>) -> Result<()> {
    let t0 = Instant::now();
    // Validasi dulu biar error cepat sebelum spawn ffmpeg.
    let ffprobe = tool_bin("ffprobe", args.ffmpeg_dir)?;
    let ffmpeg = tool_bin("ffmpeg", args.ffmpeg_dir)?;
    let cap = CaptionBackend::parse(args.legacy_engine.unwrap_or(args.cap))?.resolve()?;
    let enc = if args.legacy_hw_encode {
        EncodeBackend::parse(args.legacy_hw_encoder)?
    } else {
        EncodeBackend::parse(args.enc)?
    };
    let (hw_encode, hw_encoder) = resolve_encode(enc, &ffmpeg)?;
    println!(
        "render {} + {} ({}) → {} · caption={} · encode={}",
        args.video.display(),
        args.srt.display(),
        args.template,
        args.out.display(),
        cap.engine_arg(),
        if hw_encode { hw_encoder } else { "libx264" }
    );
    let _ = ffprobe;
    let mut last_pct = 0u32;
    render_video(
        &RenderVideoOpts {
            video: args.video,
            srt: args.srt,
            template: args.template,
            out: args.out,
            params: args.params,
            fonts: args.fonts,
            ffmpeg_dir: args.ffmpeg_dir,
            crf: args.crf,
            preset: args.preset,
            engine: cap.engine_arg(),
            hw_encode,
            hw_encoder,
            hwaccel: args.hwaccel,
        },
        |done, total| {
            let pct = if total > 0 { done * 100 / total } else { 0 };
            if pct != last_pct {
                last_pct = pct;
                eprint!("\r{pct}% ({done}/{total})");
            }
        },
    )?;
    eprintln!();
    println!("selesai → {} · {:?}", args.out.display(), t0.elapsed());
    Ok(())
}

/// Lock kandidat encode sebelum job dimulai. `auto` memilih encoder pertama
/// yang benar-benar ada di build ffmpeg; pilihan eksplisit yang tidak ada
/// adalah hard error (tidak turun diam-diam ke libx264).
fn resolve_encode(enc: EncodeBackend, ffmpeg: &Path) -> Result<(bool, &'static str)> {
    if enc == EncodeBackend::Cpu {
        return Ok((false, "libx264"));
    }
    if let Some(name) = enc.hw_encoder() {
        if !render::hw_encoder_available(ffmpeg, name) {
            bail!(
                "encoder {name} tidak tersedia di build ffmpeg ini; pilih --enc cpu atau encoder lain"
            );
        }
        eprintln!("[encode] locked: {name}");
        return Ok((true, name));
    }
    for name in backend::AUTO_ENCODERS {
        if render::hw_encoder_available(ffmpeg, name) {
            eprintln!("[encode] auto locked: {name}");
            return Ok((true, name));
        }
    }
    eprintln!("[encode] auto: tidak ada encoder hardware tersedia → libx264");
    Ok((false, "libx264"))
}

// ── serve ──────────────────────────────────────────────────────────────────

fn cmd_serve(bind: &str, port: u16) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("buat tokio runtime")?;
    rt.block_on(server::serve(bind, port))
}
