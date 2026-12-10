//! Admission, font and image resolution, and bounded rendering at the usvg boundary.
use super::{Artwork, DocumentDepth, RenderDocument};
use crate::{Config, GuardError, MAX_PIXELS, limits};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg,
};
use std::sync::{Arc, Mutex};

// Only this renderer can attest that all deferred checks succeeded.
#[derive(Debug)]
pub(crate) struct ParsedArtwork(usvg::Tree);

impl std::ops::Deref for ParsedArtwork {
    type Target = usvg::Tree;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl ParsedArtwork {
    pub(crate) fn serialized(&self) -> Artwork {
        Artwork(
            self.0
                .to_string(&usvg::WriteOptions {
                    preserve_text: true,
                    ..usvg::WriteOptions::default()
                })
                .into_bytes(),
        )
    }
}

struct EmbeddedResources {
    current: DocumentDepth,
    error: Option<GuardError>,
}

fn embedded_resolver(resources: &Mutex<EmbeddedResources>) -> usvg::ImageHrefResolver<'_> {
    let data_resolver = usvg::ImageHrefResolver::default_data_resolver();
    // A fragment or malformed data URL must never become a cwd-relative
    // filename. usvg resolves supported scene fragments before this hook.
    usvg::ImageHrefResolver {
        resolve_string: Box::new(|_, _| None),
        resolve_data: Box::new(move |mime, data, options| {
            // text/plain is also sniffed as SVG by usvg, except for these
            // supported raster signatures. Other MIME types never parse XML.
            if mime != "image/svg+xml" {
                let recognized = match limits::raster(&data) {
                    Ok(recognized) => recognized,
                    Err(error) => {
                        resources.lock().unwrap().error = Some(error);
                        return None;
                    }
                };
                if recognized || mime != "text/plain" {
                    return data_resolver(mime, data, options);
                }
            }
            let parent = resources.lock().unwrap().current;
            let document = match RenderDocument::embedded(&data, parent) {
                Ok(checked) => checked,
                Err(error) => {
                    resources.lock().unwrap().error = Some(error);
                    return None;
                }
            };
            resources.lock().unwrap().current = document.depth;
            let image = data_resolver(mime, document.into_bytes().into(), options);
            resources.lock().unwrap().current = parent;
            image
        }),
    }
}

pub(crate) struct Renderer {
    fontdb: Arc<usvg::fontdb::Database>,
    scale: f32,
    isolated_fonts: bool,
}

impl Renderer {
    pub(crate) fn new(config: &Config) -> Self {
        let mut database = usvg::fontdb::Database::new();
        if !config.isolated_fonts {
            database.load_system_fonts();
        }
        for directory in &config.font_dirs {
            database.load_fonts_dir(directory);
        }
        Self {
            fontdb: Arc::new(database),
            scale: config.scale,
            isolated_fonts: config.isolated_fonts,
        }
    }

    pub(crate) fn parse_artwork(&self, input: &Artwork) -> Result<ParsedArtwork, GuardError> {
        let document = RenderDocument::root(input)?;
        let resources = Mutex::new(EmbeddedResources {
            current: document.depth,
            error: None,
        });
        let issues = Mutex::new(Vec::new());
        let select = usvg::FontResolver::default_font_selector();
        let fallback = usvg::FontResolver::default_fallback_selector();
        let resolver = usvg::FontResolver {
            select_font: Box::new(|font, db| {
                let id = select(font, db).filter(|id| {
                    if !self.isolated_fonts {
                        return true;
                    }
                    let face = db.face(*id).unwrap();
                    font.families().iter().any(|family| {
                        use usvg::fontdb::Family;
                        let family = match family {
                            usvg::FontFamily::Named(name) => Family::Name(name),
                            usvg::FontFamily::Serif => Family::Serif,
                            usvg::FontFamily::SansSerif => Family::SansSerif,
                            usvg::FontFamily::Monospace => Family::Monospace,
                            usvg::FontFamily::Cursive => Family::Cursive,
                            usvg::FontFamily::Fantasy => Family::Fantasy,
                        };
                        face.families
                            .iter()
                            .any(|(name, _)| name == db.family_name(&family))
                    })
                });
                if self.isolated_fonts && id.is_none() {
                    issues
                        .lock()
                        .unwrap()
                        .push(format!("missing font family {:?}", font.families()));
                }
                id
            }),
            select_fallback: Box::new(|ch, used, db| {
                let id = fallback(ch, used, db);
                if self.isolated_fonts && id.is_none() {
                    issues
                        .lock()
                        .unwrap()
                        .push(format!("missing glyph U+{:04X}", u32::from(ch)));
                }
                id
            }),
        };
        let options = usvg::Options {
            font_resolver: resolver,
            fontdb: self.fontdb.clone(),
            resources_dir: None,
            image_href_resolver: embedded_resolver(&resources),
            ..usvg::Options::default()
        };
        let tree = usvg::Tree::from_data(&document.source, &options)
            .map_err(|error| GuardError(format!("cannot parse SVG for rendering: {error}")))?;
        if let Some(error) = resources.lock().unwrap().error.take() {
            return Err(error);
        }
        let issues = issues.lock().unwrap();
        if !issues.is_empty() {
            return Err(GuardError(format!(
                "isolated fonts: {}; supply matching fonts with --font-dir",
                issues.join("; ")
            )));
        }
        if self.isolated_fonts {
            validate_glyphs(tree.root())?;
        }
        Ok(ParsedArtwork(tree))
    }

    pub(crate) fn render_artwork(
        &self,
        source: &Artwork,
        canvas: Option<(u32, u32)>,
    ) -> Result<Pixmap, GuardError> {
        self.render_tree(&self.parse_artwork(source)?, canvas)
    }

    pub(crate) fn render_tree(
        &self,
        tree: &ParsedArtwork,
        canvas: Option<(u32, u32)>,
    ) -> Result<Pixmap, GuardError> {
        // Keep the original raster extent without changing SVG viewport coordinates.
        let (width, height) = canvas.unwrap_or_else(|| {
            (
                (tree.size().width() * self.scale).ceil() as u32,
                (tree.size().height() * self.scale).ceil() as u32,
            )
        });
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err(GuardError(
                "rendered SVG exceeds the pixel limit".to_string(),
            ));
        }
        limits::tree(tree, self.scale, (width, height))?;
        let mut pixmap = Pixmap::new(width, height)
            .ok_or_else(|| GuardError("cannot allocate SVG render buffer".to_string()))?;
        resvg::render(
            tree,
            Transform::from_scale(self.scale, self.scale),
            &mut pixmap.as_mut(),
        );
        Ok(pixmap)
    }
}

// A fallback callback can succeed while usvg abandons reshaping. Check the
// actual positioned output, not the availability of a candidate font.
fn validate_glyphs(group: &usvg::Group) -> Result<(), GuardError> {
    for node in group.children() {
        match node {
            usvg::Node::Text(text) => {
                for span in text.layouted() {
                    for glyph in &span.positioned_glyphs {
                        if glyph.id.0 == 0 {
                            let codepoints = if glyph.text.is_empty() {
                                "cluster not attributed by renderer".to_string()
                            } else {
                                glyph
                                    .text
                                    .chars()
                                    .map(|ch| format!("U+{:04X}", u32::from(ch)))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            };
                            return Err(GuardError(format!(
                                "isolated fonts: unresolved shaped glyph ({codepoints}); supply a font covering the entire text run with --font-dir or simplify its shaping"
                            )));
                        }
                    }
                }
            }
            usvg::Node::Group(child) => validate_glyphs(child)?,
            _ => {}
        }
        let mut result = Ok(());
        node.subroots(|root| {
            if result.is_ok() {
                result = validate_glyphs(root);
            }
        });
        result?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::alpha_sum;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    impl Renderer {
        pub(crate) fn parse(&self, raw: &[u8]) -> Result<ParsedArtwork, GuardError> {
            self.parse_artwork(&Artwork::admit(raw.to_vec())?)
        }

        pub(crate) fn render(
            &self,
            raw: &[u8],
            canvas: Option<(u32, u32)>,
        ) -> Result<Pixmap, GuardError> {
            self.render_artwork(&Artwork::admit(raw.to_vec())?, canvas)
        }
    }

    // Mask accounting depends on visible glyphs, not the host's default family
    // alias. This selects actual installed faces; it never skips the test.
    pub(crate) fn with_available_font(source: &str, renderer: &Renderer) -> Result<String, String> {
        for face in renderer.fontdb.faces() {
            for (family, _) in &face.families {
                let family = quick_xml::escape::escape(family);
                let source = source.replace("<text ", &format!("<text font-family=\"{family}\" "));
                if let Ok(image) = renderer.render(source.as_bytes(), None)
                    && alpha_sum(&image) > 0
                {
                    return Ok(source);
                }
            }
        }
        Err(format!(
            "SVG render tests require a usable installed font: loaded faces={}, default family={}, serif mapping={}. On Debian/Ubuntu provision fontconfig and fonts-dejavu-core before cargo test; do not skip mask-budget tests.",
            renderer.fontdb.len(),
            usvg::Options::default().font_family,
            renderer.fontdb.family_name(&usvg::fontdb::Family::Serif)
        ))
    }

    pub(crate) fn font_backed_budget_fixture(name: &str) -> PathBuf {
        let source = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap();
        let mut renderer = Renderer::new(&Config::default());
        // Validate the named family and final glyph coverage, not fallback to an
        // unrelated host default. The test database was intentionally discovered.
        renderer.isolated_fonts = true;
        let source =
            with_available_font(&source, &renderer).unwrap_or_else(|error| panic!("{error}"));
        let path =
            std::env::temp_dir().join(format!("pira-svg-budget-{}-{name}", std::process::id()));
        fs::write(&path, source).unwrap();
        path
    }

    #[test]
    fn font_prerequisite_distinguishes_empty_inventory_from_unmapped_defaults() {
        let source = include_str!("../../../crates/pira_svg_check/tests/fixtures/two_labels.svg");
        let empty = Renderer {
            fontdb: Arc::new(usvg::fontdb::Database::new()),
            scale: 1.0,
            isolated_fonts: false,
        };
        assert_eq!(
            alpha_sum(&empty.render(source.as_bytes(), None).unwrap()),
            0
        );
        assert!(
            with_available_font(source, &empty)
                .unwrap_err()
                .contains("loaded faces=0")
        );

        let mut renderer = Renderer::new(&Config::default());
        let database = Arc::make_mut(&mut renderer.fontdb);
        let defaults: Vec<_> = database
            .faces()
            .filter(|face| {
                face.families
                    .iter()
                    .any(|(name, _)| name == "Times New Roman")
            })
            .map(|face| face.id)
            .collect();
        for id in defaults {
            database.remove_face(id);
        }
        database.set_serif_family("PiraUnavailableDefault");
        // Reproduce the same transparent masks with a NONEMPTY font database.
        // A font-count check alone would not establish the CI prerequisite.
        assert_eq!(
            alpha_sum(&renderer.render(source.as_bytes(), None).unwrap()),
            0
        );
        renderer.isolated_fonts = true;
        let explicit =
            with_available_font(source, &renderer).unwrap_or_else(|error| panic!("{error}"));
        assert!(!renderer.fontdb.is_empty());
        assert!(alpha_sum(&renderer.render(explicit.as_bytes(), None).unwrap()) > 0);
    }
}
