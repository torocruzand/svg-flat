//! Integration guides: connecting svg-flat to fonts, image decoders, GPU
//! renderers and GUI toolkits.
//!
//! This module contains no code, only documentation. svg-flat has no
//! dependencies, so everything it does not do itself is a small trait
//! the host implements or a buffer the host copies. The runnable examples
//! below use self-contained mocks; the `ignore`d ones show the same
//! pattern with a popular crate. They were compile-checked against
//! rustybuzz 0.20 (ttf-parser 0.25), cosmic-text 0.19, image 0.25,
//! vello 0.12, softbuffer 0.4, tiny-skia 0.12, egui 0.37 and iced 0.14;
//! other versions may differ. Complete programs live in the
//! repository's
//! [`examples/`](https://github.com/torocruzand/svg-flat/tree/main/examples)
//! directory.
//!
//! | Need | svg-flat side | Host side |
//! |---|---|---|
//! | [Text](#text-glyphoutliner) | [`GlyphOutliner`] | `rustybuzz` + `ttf-parser`, `cosmic-text`, an engine's font system |
//! | [JPEG / GIF / WebP images](#images-imagedecoder) | [`ImageDecoder`] | the `image` crate, platform codecs |
//! | [GPU rendering](#gpu-rendering-vectorscene) | [`VectorScene`], [`SceneCommand`], [`PathId`], [`GradientId`] | `vello`, `wgpu`, `lyon` tessellation |
//! | [CPU rendering in a window](#cpu-rendering-in-gui-windows-pixmap) | [`Pixmap`], [`Rasterizer`] | `softbuffer`, `tiny-skia`, `egui`, `iced` |
//! | [Programmatic scenes](#hybrid-scenes-shapes-and-documents-together) | [`VectorScene::push_fill`], [`VectorScene::push_document`] | your own shapes |
//!
//! # Text (`GlyphOutliner`)
//!
//! svg-flat bundles no fonts and no Unicode tables. For every run of text
//! it calls [`GlyphOutliner::outline`] with a [`TextRequest`] (text, font
//! family, size, weight, style, direction, orientation) and expects a
//! [`TextOutline`]: the glyph outlines of the whole run as one [`Path`] in
//! user units, origin at the start of the baseline, **y pointing down**,
//! plus the run's advance. Without an outliner, `<text>` is skipped.
//!
//! A minimal outliner that draws every character as a box (a "tofu"
//! font), enough to see layout working:
//!
//! ```
//! use svg_flat::{Color, GlyphOutliner, Path, RenderOptions, SvgDocument, TextOutline, TextRequest};
//!
//! struct TofuFont;
//!
//! impl GlyphOutliner for TofuFont {
//!     fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
//!         let em = req.font_size;
//!         let mut path = Path::new();
//!         let mut pen = 0.0;
//!         for ch in req.text.chars() {
//!             if !ch.is_whitespace() {
//!                 // A glyph box from the baseline up to 0.7 em (y down).
//!                 path.extend(&Path::rect(pen + 0.05 * em, -0.7 * em, 0.5 * em, 0.7 * em, 0.0, 0.0));
//!             }
//!             pen += 0.6 * em;
//!         }
//!         Some(TextOutline::new(path, pen))
//!     }
//! }
//!
//! let doc = SvgDocument::parse(
//!     r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="20">
//!         <text x="2" y="16" font-size="16" fill="black">Hi</text>
//!     </svg>"#,
//! )?;
//! let opts = RenderOptions::default().glyph_outliner(Some(&TofuFont));
//! let pixmap = doc.render_rgba_with_options(100, 20, Color::BLACK, &opts)?;
//! assert_eq!(pixmap.pixel(8, 10).map(|c| c.a), Some(255)); // inside the first box
//! assert_eq!(pixmap.pixel(80, 10).map(|c| c.a), Some(0)); // past the text
//! # Ok::<(), svg_flat::SvgError>(())
//! ```
//!
//! ## With `rustybuzz` and `ttf-parser`
//!
//! Shape the run with rustybuzz, then walk each glyph's outline with
//! `ttf-parser`'s `OutlineBuilder`, scaling font units to `font_size` and
//! flipping y (fonts are y-up, SVG is y-down). Resolve
//! `req.font_family` / `font_weight` / `italic` to a face with your own
//! font database (for example `fontdb`). Use the `ttf_parser` that
//! rustybuzz re-exports (`rustybuzz::ttf_parser`) or the same version, so
//! the `OutlineBuilder` trait matches.
//!
//! ```ignore
//! use svg_flat::{GlyphOutliner, Path, Point, TextOutline, TextRequest};
//!
//! struct Fonts {
//!     data: Vec<u8>, // one face; a real host looks faces up by family
//! }
//!
//! struct Sink<'a> {
//!     path: &'a mut Path,
//!     scale: f32,
//!     dx: f32,
//!     dy: f32,
//! }
//!
//! impl Sink<'_> {
//!     fn pt(&self, x: f32, y: f32) -> Point {
//!         Point::new(self.dx + x * self.scale, self.dy - y * self.scale)
//!     }
//! }
//!
//! impl ttf_parser::OutlineBuilder for Sink<'_> {
//!     fn move_to(&mut self, x: f32, y: f32) { let p = self.pt(x, y); self.path.move_to(p) }
//!     fn line_to(&mut self, x: f32, y: f32) { let p = self.pt(x, y); self.path.line_to(p) }
//!     fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
//!         let (c, p) = (self.pt(x1, y1), self.pt(x, y));
//!         self.path.quad_to(c, p);
//!     }
//!     fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
//!         let (c1, c2, p) = (self.pt(x1, y1), self.pt(x2, y2), self.pt(x, y));
//!         self.path.cubic_to(c1, c2, p);
//!     }
//!     fn close(&mut self) { self.path.close() }
//! }
//!
//! impl GlyphOutliner for Fonts {
//!     fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
//!         let face = rustybuzz::Face::from_slice(&self.data, 0)?;
//!         let mut buffer = rustybuzz::UnicodeBuffer::new();
//!         buffer.push_str(req.text);
//!         buffer.set_direction(if req.rtl {
//!             rustybuzz::Direction::RightToLeft
//!         } else {
//!             rustybuzz::Direction::LeftToRight
//!         });
//!         let glyphs = rustybuzz::shape(&face, &[], buffer);
//!         let scale = req.font_size / face.units_per_em() as f32;
//!         let (mut path, mut pen) = (Path::new(), 0.0);
//!         for (info, pos) in glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()) {
//!             let mut sink = Sink {
//!                 path: &mut path,
//!                 scale,
//!                 dx: pen + pos.x_offset as f32 * scale,
//!                 dy: -(pos.y_offset as f32) * scale,
//!             };
//!             face.outline_glyph(ttf_parser::GlyphId(info.glyph_id as u16), &mut sink);
//!             pen += pos.x_advance as f32 * scale;
//!         }
//!         Some(TextOutline::new(path, pen))
//!     }
//! }
//! ```
//!
//! For vertical text, `req.orientation` is [`TextOrientation::Mixed`] or
//! [`TextOrientation::Upright`]: shape with a top-to-bottom direction,
//! centre glyphs on x = 0 and return the vertical advance.
//!
//! ## Grapheme clusters and bidi
//!
//! Two provided methods ask the host for Unicode answers its shaper
//! already has. Their defaults treat every `char` as a cluster and all text
//! as left-to-right, which is fine for Latin text. Override them to keep
//! combining marks and emoji sequences whole and to reorder right-to-left
//! and mixed text:
//!
//! ```ignore
//! use unicode_bidi::{BidiInfo, Level};
//! use unicode_segmentation::UnicodeSegmentation;
//!
//! impl GlyphOutliner for Fonts {
//!     // fn outline(...) as above
//!
//!     fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
//!         text.grapheme_indices(true).map(|(i, _)| i).collect()
//!     }
//!
//!     fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> {
//!         let base = if rtl { Level::rtl() } else { Level::ltr() };
//!         let info = BidiInfo::new(text, Some(base));
//!         // `levels` holds one entry per byte: take one per `char`.
//!         text.char_indices().map(|(i, _)| info.levels[i].number()).collect()
//!     }
//! }
//! ```
//!
//! With **cosmic-text**, keep a `FontSystem` in the outliner, pick a font
//! with `font_system.db().query(..)` from the request's family, weight and
//! style, shape with `ShapeLine` or `Buffer`, and turn each glyph's
//! `SwashCache::get_outline_commands` into [`Path`] segments (flip y as
//! above). cosmic-text already depends on `unicode-bidi`, which
//! `bidi_levels` can use as shown above.
//!
//! Outliner answers are treated as untrusted: out-of-range or unsorted
//! cluster boundaries are dropped, bidi levels are clamped, non-finite
//! advances count as zero, and at most [`MAX_TEXT_CHARS`] characters per
//! `<text>` are laid out, which also bounds the number of calls.
//!
//! ## Text without a document
//!
//! Code that draws its own labels (charts, UI) can use the outliner
//! directly. [`TextRequest::new`] builds a request, [`TextRequest::layout`]
//! lays it out (bidi runs, `text-anchor`) and returns its outline and
//! advance for measuring, and [`VectorScene::push_text`] appends it to a
//! scene at a transform with a paint. Both give the same outlines and
//! fills as a `<text>` element with the same text and properties.
//!
//! ```
//! use svg_flat::{Color, GlyphOutliner, Path, TextAnchor, TextOutline, TextRequest, Transform, VectorScene};
//!
//! # struct TofuFont;
//! # impl GlyphOutliner for TofuFont {
//! #     fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
//! #         let w = req.text.chars().count() as f32 * req.font_size * 0.6;
//! #         let mut out = TextOutline::default();
//! #         out.path = Path::rect(0.0, -req.font_size * 0.7, w, req.font_size * 0.7, 0.0, 0.0);
//! #         out.advance = w;
//! #         Some(out)
//! #     }
//! # }
//! let fonts = TofuFont;
//! let label = TextRequest::new("Revenue", "Inter, sans-serif", 12.0).weight(600);
//! // Measure during layout...
//! let width = label.layout(&fonts, TextAnchor::Start)?.advance;
//! assert!(width > 0.0);
//! // ...then draw it centred under a tick at x = 120.
//! let mut scene = VectorScene::new(240, 160, Vec::new());
//! let at = Transform::translate(120.0, 150.0);
//! scene.push_text(&fonts, &label, TextAnchor::Middle, at, Color::BLACK.into())?;
//! # Ok::<(), svg_flat::SvgError>(())
//! ```
//!
//! # Images (`ImageDecoder`)
//!
//! svg-flat decodes PNG and SVG `data:` URIs itself and never fetches
//! external images. For every other media type it calls
//! [`ImageDecoder::decode`] with the URI's media type and decoded bytes;
//! return a straight-alpha RGBA [`Pixmap`], or `None` to skip the image.
//! Each distinct `data:` URI is decoded once per document and cached.
//!
//! A mock decoder for a made-up raw format (`width`, `height`, then RGBA
//! bytes):
//!
//! ```
//! use svg_flat::{Color, ImageDecoder, Pixmap, RenderOptions, SvgDocument};
//!
//! struct RawRgba;
//!
//! impl ImageDecoder for RawRgba {
//!     fn decode(&self, mime: &str, data: &[u8]) -> Option<Pixmap> {
//!         if mime != "image/x-raw-rgba" {
//!             return None;
//!         }
//!         let [w, h, pixels @ ..] = data else { return None };
//!         Pixmap::from_rgba(u32::from(*w), u32::from(*h), pixels.to_vec())
//!     }
//! }
//!
//! // A 2×1 image: red, blue.
//! let doc = SvgDocument::parse(
//!     r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1">
//!         <image width="2" height="1" image-rendering="pixelated"
//!                href="data:image/x-raw-rgba;base64,AgH/AAD/AAD//w=="/>
//!     </svg>"#,
//! )?;
//! let opts = RenderOptions::default().image_decoder(Some(&RawRgba));
//! let pixmap = doc.render_rgba_with_options(2, 1, Color::BLACK, &opts)?;
//! assert_eq!(pixmap.pixel(0, 0), Some(Color::rgb(255, 0, 0)));
//! assert_eq!(pixmap.pixel(1, 0), Some(Color::rgb(0, 0, 255)));
//! # Ok::<(), svg_flat::SvgError>(())
//! ```
//!
//! ## With the `image` crate
//!
//! The bytes come from an untrusted document, so **limit the decoder
//! before it allocates**: svg-flat discards results over
//! [`MAX_IMAGE_PIXELS`](crate::image::MAX_IMAGE_PIXELS) and charges the
//! rest to [`RenderLimits::max_image_bytes`], but it cannot stop a decoder
//! that allocates gigabytes first.
//!
//! ```ignore
//! use std::io::Cursor;
//! use svg_flat::{ImageDecoder, Pixmap};
//!
//! struct ImageCrate;
//!
//! impl ImageDecoder for ImageCrate {
//!     fn decode(&self, mime: &str, data: &[u8]) -> Option<Pixmap> {
//!         let format = image::ImageFormat::from_mime_type(mime)?; // image/jpeg, image/webp, image/gif, …
//!         let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
//!         let mut limits = image::Limits::default();
//!         limits.max_image_width = Some(4096);
//!         limits.max_image_height = Some(4096);
//!         limits.max_alloc = Some(64 << 20);
//!         reader.limits(limits);
//!         let rgba = reader.decode().ok()?.to_rgba8(); // straight alpha
//!         let (w, h) = rgba.dimensions();
//!         Pixmap::from_rgba(w, h, rgba.into_raw())
//!     }
//! }
//!
//! // RenderOptions::default().image_decoder(Some(&ImageCrate))
//! ```
//!
//! # GPU rendering (`VectorScene`)
//!
//! [`SvgDocument::flatten`] resolves everything SVG-specific (CSS,
//! `<use>`, markers, units, viewports, `preserveAspectRatio`) and returns
//! a flat list of [`SceneCommand`]s in painter's order:
//!
//! * [`SceneCommand::Fill`] / [`SceneCommand::Stroke`]: a shared
//!   [`Path`] (`Arc`, user space; only move / line / quad / cubic / close
//!   segments), a [`Transform`] from user space to device pixels, a
//!   [`Paint`] and a fill rule or [`StrokeStyle`] (in user units: stroke
//!   in user space, then transform, as `vello` and `kurbo` do).
//! * [`SceneCommand::Image`]: a decoded RGBA [`Pixmap`] and its transform.
//! * [`SceneCommand::PushLayer`] … [`SceneCommand::PopLayer`]: an
//!   isolated group composited with opacity, an optional [`ClipPath`],
//!   [`Mask`], [`BlendMode`] and filter.
//!
//! A host walks the list once per frame. Element geometry and resolved
//! gradient stops are cached per document, so an unchanged element yields
//! the same `Arc` every frame: key GPU buffers by [`PathId`] /
//! [`GradientId`] and upload only what is new. This holds for every
//! shape element; the exception is a basic shape whose percentage units
//! resolve differently from one use to the next (a `<symbol>` drawn at
//! several sizes), which gets fresh geometry. Keep a
//! [`Weak`](std::sync::Weak) next to each entry to know when it can be
//! evicted (and to rule out a reused address).
//! [`SvgDocument::flatten_into`] refills one scene without reallocating.
//!
//! ```
//! use std::collections::HashMap;
//! use std::sync::{Arc, Weak};
//! use svg_flat::{Color, Paint, Path, PathId, RenderOptions, SceneCommand, SvgDocument, VectorScene};
//!
//! /// Stand-in for a GPU vertex buffer handle.
//! struct Mesh { segments: usize }
//!
//! #[derive(Default)]
//! struct GpuCache { meshes: HashMap<PathId, (Weak<Path>, Mesh)>, uploads: usize }
//!
//! impl GpuCache {
//!     fn mesh(&mut self, id: PathId, path: &Arc<Path>) -> &Mesh {
//!         let entry = self.meshes.entry(id).or_insert_with(|| (Weak::new(), Mesh { segments: 0 }));
//!         if entry.0.upgrade().is_none_or(|p| !Arc::ptr_eq(&p, path)) {
//!             // New or stale: tessellate and upload (lyon, vello, …).
//!             *entry = (Arc::downgrade(path), Mesh { segments: path.segments().len() });
//!             self.uploads += 1;
//!         }
//!         &entry.1
//!     }
//!     /// Drops meshes whose geometry no longer exists.
//!     fn evict(&mut self) { self.meshes.retain(|_, (w, _)| w.strong_count() > 0); }
//! }
//!
//! let doc = SvgDocument::parse(
//!     r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
//!         <path id="p" d="M1 1 H9 V9 Z" fill="teal"/>
//!         <g opacity="0.5"><use href="#p" x="1"/><circle cx="5" cy="5" r="2"/></g>
//!     </svg>"##,
//! )?;
//! let (mut scene, mut cache, opts) = (VectorScene::default(), GpuCache::default(), RenderOptions::default());
//!
//! for _frame in 0..3 {
//!     doc.flatten_into(&mut scene, 512, 512, Color::BLACK, &opts);
//!     let mut layer_depth = 0;
//!     for cmd in scene.commands() {
//!         match cmd {
//!             SceneCommand::Fill(fill) => {
//!                 let _mesh = cache.mesh(fill.path_id(), &fill.path);
//!                 match &fill.paint {
//!                     Paint::Solid(_color) => { /* bind a solid-color pipeline */ }
//!                     Paint::LinearGradient(g) => { let _ramp_key = g.stops_id(); }
//!                     Paint::RadialGradient(g) => { let _ramp_key = g.stops_id(); }
//!                     _ => { /* patterns: see below */ }
//!                 }
//!                 // draw(mesh, fill.transform, fill.rule)
//!             }
//!             SceneCommand::Stroke(stroke) => {
//!                 let _mesh = cache.mesh(stroke.path_id(), &stroke.path);
//!                 // stroke(mesh, stroke.transform, &stroke.style, &stroke.paint)
//!             }
//!             SceneCommand::PushLayer(layer) => {
//!                 layer_depth += 1;
//!                 // begin an offscreen target: layer.opacity, layer.clip, layer.blend
//!                 let _ = layer.opacity;
//!             }
//!             SceneCommand::PopLayer => layer_depth -= 1,
//!             SceneCommand::Image(_image) => { /* upload image.image once per Arc */ }
//!             _ => {} // the enum is non_exhaustive
//!         }
//!     }
//!     assert_eq!(layer_depth, 0);
//!     cache.evict();
//! }
//! // The `<path>` (shared by its `<use>`) and the `<circle>` are each
//! // uploaded once; later frames reuse them.
//! assert_eq!(cache.uploads, 2);
//! # Ok::<(), svg_flat::SvgError>(())
//! ```
//!
//! For 60–120 FPS loops: parse once, keep one [`VectorScene`] (and one
//! [`Rasterizer`] if you also rasterize), call
//! [`flatten_into`](crate::SvgDocument::flatten_into) only when the size, current
//! color or document changes, and reuse uploads by id. Clones of a
//! document share its caches, and documents are `Send + Sync`, so a
//! loader thread can parse while the render thread draws.
//!
//! ## Translating to `vello`
//!
//! Paths map one to one onto `kurbo::BezPath`, transforms onto
//! `kurbo::Affine` and layers onto `push_layer` / `pop_layer`. Features a
//! GPU API lacks (masks, filters, patterns) can fall back to the CPU:
//! render the layer's commands into a [`Pixmap`] with
//! [`VectorScene::new`] and [`VectorScene::render`], and draw it as an
//! image.
//!
//! ```ignore
//! use vello::kurbo::{Affine, BezPath, Cap, Join, Rect, Stroke};
//! use vello::peniko::{BlendMode, Color, Fill, Mix};
//! use svg_flat::{FillRule, LineCap, LineJoin, PathSegment, SceneCommand, Transform, VectorScene};
//!
//! fn bez(path: &svg_flat::Path) -> BezPath {
//!     let mut b = BezPath::new();
//!     let p = |p: svg_flat::Point| (f64::from(p.x), f64::from(p.y));
//!     for seg in path.segments() {
//!         match *seg {
//!             PathSegment::MoveTo(a) => b.move_to(p(a)),
//!             PathSegment::LineTo(a) => b.line_to(p(a)),
//!             PathSegment::QuadTo(c, a) => b.quad_to(p(c), p(a)),
//!             PathSegment::CubicTo(c1, c2, a) => b.curve_to(p(c1), p(c2), p(a)),
//!             PathSegment::Close => b.close_path(),
//!         }
//!     }
//!     b
//! }
//!
//! fn affine(t: &Transform) -> Affine {
//!     Affine::new([t.a, t.b, t.c, t.d, t.e, t.f])
//! }
//!
//! fn encode(scene: &VectorScene, out: &mut vello::Scene, cache: &mut PathCache) {
//!     let canvas = Rect::new(0.0, 0.0, f64::from(scene.width), f64::from(scene.height));
//!     for cmd in scene.commands() {
//!         match cmd {
//!             SceneCommand::Fill(f) => {
//!                 let rule = if f.rule == FillRule::EvenOdd { Fill::EvenOdd } else { Fill::NonZero };
//!                 let path = cache.get_or_insert(f.path_id(), &f.path, bez);
//!                 out.fill(rule, affine(&f.transform), brush(&f.paint), None, path);
//!             }
//!             SceneCommand::Stroke(s) => {
//!                 let style = Stroke::new(f64::from(s.style.width))
//!                     .with_miter_limit(f64::from(s.style.miter_limit))
//!                     .with_caps(match s.style.cap { LineCap::Round => Cap::Round, LineCap::Square => Cap::Square, _ => Cap::Butt })
//!                     .with_join(match s.style.join { LineJoin::Round => Join::Round, LineJoin::Bevel => Join::Bevel, _ => Join::Miter })
//!                     .with_dashes(f64::from(s.style.dash_offset), s.style.dash_array.iter().map(|&d| f64::from(d)));
//!                 let path = cache.get_or_insert(s.path_id(), &s.path, bez);
//!                 out.stroke(&style, affine(&s.transform), brush(&s.paint), None, path);
//!             }
//!             SceneCommand::PushLayer(l) => {
//!                 // One clip shape maps directly; several are a union, a
//!                 // mask or a filter needs the CPU fallback described above.
//!                 let blend = BlendMode::from(Mix::Normal); // map l.blend
//!                 match l.clip.as_ref().and_then(|c| c.shapes.first()) {
//!                     Some(shape) => {
//!                         let rule = if shape.rule == FillRule::EvenOdd { Fill::EvenOdd } else { Fill::NonZero };
//!                         out.push_layer(rule, blend, l.opacity, affine(&shape.transform), &bez(&shape.path))
//!                     }
//!                     None => out.push_layer(Fill::NonZero, blend, l.opacity, Affine::IDENTITY, &canvas),
//!                 }
//!             }
//!             SceneCommand::PopLayer => out.pop_layer(),
//!             SceneCommand::Image(_) => { /* peniko::Image from image.image.data(), drawn with image.transform */ }
//!             _ => {}
//!         }
//!     }
//! }
//! // `brush` maps Paint::Solid to Color::from_rgba8(r, g, b, a) and gradients
//! // to peniko::Gradient (stops, spread, with the gradient's own transform as
//! // the brush transform); `PathCache` is the PathId-keyed cache shown above.
//! ```
//!
//! # CPU rendering in GUI windows (`Pixmap`)
//!
//! [`SvgDocument::render_rgba`] returns a [`Pixmap`]: tightly packed,
//! straight-alpha (unpremultiplied) `RGBA8`, row-major, top row first.
//! Conversions cover the common window and image formats:
//!
//! | Target | Call | Layout |
//! |---|---|---|
//! | `softbuffer` | [`Pixmap::to_0rgb_u32`] | `u32` per pixel, `0x00RRGGBB`, composited over an opaque background |
//! | `tiny-skia` | [`Pixmap::to_premultiplied`] | premultiplied RGBA8 |
//! | `egui`, `iced`, `image`, most texture uploads | [`Pixmap::data`] / [`Pixmap::into_data`] | straight RGBA8 |
//! | files | [`Pixmap::encode_png`] | PNG (uncompressed) |
//!
//! ```
//! use svg_flat::{Color, SvgDocument};
//!
//! let doc = SvgDocument::parse(
//!     r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1">
//!         <rect width="1" height="1" fill="red" fill-opacity="0.5"/>
//!     </svg>"#,
//! )?;
//! let pixmap = doc.try_render_rgba(2, 1, Color::BLACK)?;
//! assert_eq!(pixmap.pixel(0, 0), Some(Color::rgba(255, 0, 0, 128)));
//!
//! // softbuffer: composited over white, packed 0RGB.
//! let frame: Vec<u32> = pixmap.to_0rgb_u32(Color::WHITE);
//! assert_eq!(frame, [0x00FF_7F7F, 0x00FF_FFFF]);
//!
//! // tiny-skia: premultiplied RGBA.
//! assert_eq!(&pixmap.to_premultiplied()[..4], &[128, 0, 0, 128]);
//! # Ok::<(), svg_flat::SvgError>(())
//! ```
//!
//! Redraw loops keep one [`Rasterizer`] and one [`Pixmap`] so steady-state
//! frames do not allocate: see [`Rasterizer::render_into`].
//!
//! ## `softbuffer`
//!
//! ```ignore
//! // Inside the winit redraw handler, with `surface: softbuffer::Surface<_, _>`.
//! let (w, h) = (size.width.max(1), size.height.max(1));
//! surface.resize(NonZeroU32::new(w).unwrap(), NonZeroU32::new(h).unwrap())?;
//! doc.flatten_into(&mut scene, w, h, Color::BLACK, &RenderOptions::default());
//! raster.render_into(&scene, &mut pixmap, &RasterOptions::default())?;
//! let mut buffer = surface.buffer_mut()?;
//! buffer.copy_from_slice(&pixmap.to_0rgb_u32(Color::WHITE));
//! buffer.present()?;
//! ```
//!
//! ## `tiny-skia`
//!
//! ```ignore
//! let size = tiny_skia::IntSize::from_wh(pixmap.width(), pixmap.height()).unwrap();
//! let layer = tiny_skia::Pixmap::from_vec(pixmap.to_premultiplied(), size).unwrap();
//! canvas.draw_pixmap(x, y, layer.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
//! ```
//!
//! ## `egui` and `iced`
//!
//! ```ignore
//! // egui: upload once, then `texture.set(...)` when the SVG or size changes.
//! let size = [pixmap.width() as usize, pixmap.height() as usize];
//! let image = egui::ColorImage::from_rgba_unmultiplied(size, pixmap.data());
//! let texture = ctx.load_texture("icon", image, egui::TextureOptions::LINEAR);
//! ui.image((texture.id(), texture.size_vec2()));
//!
//! // iced (with its `image` feature): an image handle from straight RGBA bytes.
//! let handle = iced::widget::image::Handle::from_rgba(pixmap.width(), pixmap.height(), pixmap.into_data());
//! let widget = iced::widget::image(handle);
//! ```
//!
//! Render at the physical pixel size (logical size × scale factor) so
//! icons stay sharp on high-DPI displays; the document scales to any size.
//!
//! # Hybrid scenes: shapes and documents together
//!
//! A [`VectorScene`] can be built by hand with
//! [`push_fill`](crate::VectorScene::push_fill),
//! [`push_stroke`](crate::VectorScene::push_stroke),
//! [`push_image`](crate::VectorScene::push_image) and
//! [`push_layer`](crate::VectorScene::push_layer) /
//! [`pop_layer`](crate::VectorScene::pop_layer), and
//! [`push_document`](crate::VectorScene::push_document) embeds a parsed SVG at
//! any transform, clipped to its viewport. The result is one command list
//! for the CPU rasterizer or a GPU host, under the same limits as a
//! document ([`RenderLimits::max_scene_commands`],
//! [`MAX_LAYER_NESTING`](crate::scene::MAX_LAYER_NESTING)): a push that
//! does not fit returns an error and leaves the scene unchanged.
//!
//! ```
//! use svg_flat::{
//!     Color, FillCommand, FillRule, LayerCommand, Paint, Path, RenderOptions, StrokeCommand, StrokeStyle,
//!     SvgDocument, Transform, VectorScene,
//! };
//!
//! let icon = SvgDocument::parse(
//!     r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
//!         <circle cx="12" cy="12" r="10" fill="currentColor"/>
//!     </svg>"#,
//! )?;
//!
//! let mut scene = VectorScene::new(128, 64, Vec::new());
//! // A card background drawn in code.
//! scene.push_fill(FillCommand::new(
//!     Path::rect(0.0, 0.0, 128.0, 64.0, 8.0, 8.0),
//!     Transform::IDENTITY,
//!     Paint::Solid(Color::rgb(240, 240, 240)),
//!     FillRule::NonZero,
//! ))?;
//! // The icon, scaled to 48 px at (8, 8), in a half-transparent layer.
//! scene.push_layer(LayerCommand::new(0.5))?;
//! scene.push_document(
//!     &icon,
//!     Transform::translate(8.0, 8.0) * Transform::scale(2.0, 2.0),
//!     Color::rgb(0, 0, 255), // currentColor
//!     &RenderOptions::default(),
//! )?;
//! scene.pop_layer()?;
//! // A stroked underline.
//! scene.push_stroke(StrokeCommand::new(
//!     Path::parse("M64 40 H120")?,
//!     Transform::IDENTITY,
//!     Color::BLACK.into(),
//!     StrokeStyle::new(2.0),
//! ))?;
//!
//! let pixmap = scene.render();
//! let center = pixmap.pixel(32, 32).unwrap(); // the icon's center
//! assert!(center.b > 200 && center.r < 150, "{center:?}");
//! assert_eq!(pixmap.pixel(90, 40), Some(Color::BLACK));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`GlyphOutliner`]: crate::GlyphOutliner
//! [`GlyphOutliner::outline`]: crate::GlyphOutliner::outline
//! [`TextRequest`]: crate::TextRequest
//! [`TextRequest::new`]: crate::TextRequest::new
//! [`TextRequest::layout`]: crate::TextRequest::layout
//! [`VectorScene::push_text`]: crate::VectorScene::push_text
//! [`MAX_TEXT_CHARS`]: crate::scene::MAX_TEXT_CHARS
//! [`TextOutline`]: crate::TextOutline
//! [`TextOrientation::Mixed`]: crate::TextOrientation::Mixed
//! [`TextOrientation::Upright`]: crate::TextOrientation::Upright
//! [`Path`]: crate::Path
//! [`ImageDecoder`]: crate::ImageDecoder
//! [`ImageDecoder::decode`]: crate::ImageDecoder::decode
//! [`Pixmap`]: crate::Pixmap
//! [`Pixmap::to_0rgb_u32`]: crate::Pixmap::to_0rgb_u32
//! [`Pixmap::to_premultiplied`]: crate::Pixmap::to_premultiplied
//! [`Pixmap::data`]: crate::Pixmap::data
//! [`Pixmap::into_data`]: crate::Pixmap::into_data
//! [`Pixmap::encode_png`]: crate::Pixmap::encode_png
//! [`Rasterizer`]: crate::Rasterizer
//! [`Rasterizer::render_into`]: crate::Rasterizer::render_into
//! [`RenderLimits::max_image_bytes`]: crate::RenderLimits::max_image_bytes
//! [`RenderLimits::max_scene_commands`]: crate::RenderLimits::max_scene_commands
//! [`VectorScene`]: crate::VectorScene
//! [`VectorScene::new`]: crate::VectorScene::new
//! [`VectorScene::render`]: crate::VectorScene::render
//! [`VectorScene::push_fill`]: crate::VectorScene::push_fill
//! [`VectorScene::push_document`]: crate::VectorScene::push_document
//! [`SceneCommand`]: crate::SceneCommand
//! [`SceneCommand::Fill`]: crate::SceneCommand::Fill
//! [`SceneCommand::Stroke`]: crate::SceneCommand::Stroke
//! [`SceneCommand::Image`]: crate::SceneCommand::Image
//! [`SceneCommand::PushLayer`]: crate::SceneCommand::PushLayer
//! [`SceneCommand::PopLayer`]: crate::SceneCommand::PopLayer
//! [`PathId`]: crate::PathId
//! [`GradientId`]: crate::GradientId
//! [`Transform`]: crate::Transform
//! [`Paint`]: crate::Paint
//! [`StrokeStyle`]: crate::StrokeStyle
//! [`ClipPath`]: crate::ClipPath
//! [`Mask`]: crate::Mask
//! [`BlendMode`]: crate::BlendMode
//! [`SvgDocument::flatten`]: crate::SvgDocument::flatten
//! [`SvgDocument::flatten_into`]: crate::SvgDocument::flatten_into
//! [`SvgDocument::render_rgba`]: crate::SvgDocument::render_rgba
