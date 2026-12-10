//! Fixed-canvas probes on the selected, pixel-equivalent artwork.
use crate::{
    Config, GuardError, alpha_sum,
    artwork::{AnnotatedArtwork, Artwork, renderer::Renderer},
    ensure_same_size,
    xml::{ElementMeta, Variant},
};
use resvg::{tiny_skia::Pixmap, usvg};

pub(super) struct PreparedScene {
    renderer: Renderer,
    pub(super) baseline: Pixmap,
    annotated: AnnotatedArtwork,
}

// Source variants cannot preserve effects whose coordinates depend on the
// original group bounds. usvg's writer serializes their resolved geometry.
fn has_scene_effects(group: &usvg::Group) -> bool {
    group.clip_path().is_some()
        || group.mask().is_some()
        || !group.filters().is_empty()
        || group.children().iter().any(|node| match node {
            usvg::Node::Group(child) => has_scene_effects(child),
            _ => false,
        })
}

pub(crate) fn prepare(source: Vec<u8>, config: &Config) -> Result<PreparedScene, GuardError> {
    let original = Artwork::admit(source)?;
    // Match author selectors before introducing any bookkeeping or overrides.
    let renderer = Renderer::new(config);
    let tree = renderer.parse_artwork(&original)?;
    let final_image = renderer.render_tree(&tree, None)?;
    let canvas = Some((final_image.width(), final_image.height()));
    let normalized = original.normalized()?;
    if renderer.render_artwork(&normalized, canvas)?.data() != final_image.data() {
        return Err(GuardError("unsupported scene analysis: style normalization changes pixels; simplify author styles".into()));
    }
    let mut annotated = normalized.annotated()?;
    if has_scene_effects(tree.root()) || annotated.has_scene_reference {
        // Resolve instance inheritance, dependencies and original effect bounds
        // before any analysis rewrite, even when no href appears in the source.
        let resolved = tree.serialized();
        let resolved_image = renderer.render_artwork(&resolved, canvas)?;
        if resolved_image.data() != final_image.data() {
            return Err(GuardError("unsupported scene analysis: renderer serialization changes pixels; simplify the artwork or its text/effects".into()));
        }
        annotated = resolved.annotated()?;
    }
    Ok(PreparedScene {
        renderer,
        baseline: final_image,
        annotated,
    })
}

impl PreparedScene {
    pub(super) fn texts(&self) -> &[ElementMeta] {
        &self.annotated.texts
    }

    pub(super) fn candidates(&self) -> &[ElementMeta] {
        &self.annotated.candidates
    }

    fn render(&self, source: &Artwork) -> Result<Pixmap, GuardError> {
        self.renderer.render_artwork(
            source,
            Some((self.baseline.width(), self.baseline.height())),
        )
    }

    pub(super) fn without(&self, key: &str) -> Result<Pixmap, GuardError> {
        let image = self.render(&self.annotated.source.rewrite(key, Variant::Remove)?)?;
        ensure_same_size(&self.baseline, &image)?;
        Ok(image)
    }

    pub(super) fn stroke(&self, key: &str) -> Result<Pixmap, GuardError> {
        self.render(&self.annotated.source.rewrite(key, Variant::IsolateStroke)?)
    }

    pub(super) fn text<'a>(
        &'a self,
        meta: &'a ElementMeta,
    ) -> Result<IsolatedText<'a>, GuardError> {
        Ok(IsolatedText {
            scene: self,
            meta,
            source: self
                .annotated
                .source
                .rewrite(&meta.key, Variant::IsolateText)?,
        })
    }
}

pub(super) struct IsolatedText<'a> {
    scene: &'a PreparedScene,
    meta: &'a ElementMeta,
    source: Artwork,
}

impl IsolatedText<'_> {
    fn render(&self, source: &Artwork) -> Result<Pixmap, GuardError> {
        if self.meta.filtered {
            // Mute only the final text composite. Removing the node would change
            // group bounds; muting the group would suppress the filter itself.
            let muted = source.rewrite(&self.meta.key, Variant::MuteText)?;
            if self
                .scene
                .render(&muted)?
                .pixels()
                .iter()
                .any(|p| p.alpha() != 0)
            {
                return Err(GuardError(format!(
                    "unsupported scene analysis: ancestor filter contributes pixels independent of glyph paint for {}; simplify the label's filter",
                    self.meta.label()
                )));
            }
        }
        self.scene.render(source)
    }

    pub(super) fn unclipped_alpha(&self) -> Result<u64, GuardError> {
        let unclipped = self.source.rewrite("", Variant::Unclip)?;
        Ok(alpha_sum(&self.render(&unclipped)?))
    }

    pub(super) fn painted(&self) -> Result<Pixmap, GuardError> {
        self.render(&self.source)
    }

    pub(super) fn coverage(&self) -> Result<Pixmap, GuardError> {
        self.render(&self.source.rewrite("", Variant::TextCoverage)?)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use resvg::tiny_skia::Transform;
    use std::{fs, path::Path, sync::Arc};

    #[test]
    fn complex_coverage_matches_complete_reference_runs() {
        let directory =
            std::env::temp_dir().join(format!("pira-svg-shaping-oracle-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let mut database = usvg::fontdb::Database::new();
        for name in ["Georgia.ttf", "Arial Unicode.ttf"] {
            let path = Path::new("/System/Library/Fonts/Supplemental").join(name);
            fs::copy(&path, directory.join(name)).expect("mixed-script regression requires macOS Georgia and Arial Unicode supplemental fonts");
            database.load_font_file(path).unwrap();
        }
        let reference = usvg::Options {
            fontdb: Arc::new(database),
            ..Default::default()
        };
        let config = Config {
            font_dirs: vec![directory.clone()],
            isolated_fonts: true,
            scale: 1.0,
            ..Default::default()
        };
        enum Direction {
            Ltr,
            Rtl,
        }
        use Direction::{Ltr, Rtl};

        // Expected logical runs, in visual run order (the SVG has LTR base
        // direction). Reverse RTL *clusters*, not their component characters.
        for runs in [
            &[("لا", Rtl)][..],
            &[("क्ष", Ltr)][..],
            &[("ffi 汉", Ltr)][..],
            &[("A ", Ltr), ("لا ب", Rtl), (" Z", Ltr)][..],
        ] {
            let content: String = runs.iter().map(|(text, _)| *text).collect();
            let source = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='300' height='100'><text x='20' y='50' font-size='24' font-family='Georgia'>{content}</text></svg>"
            );
            let tree = usvg::Tree::from_str(&source, &reference).unwrap();
            let [usvg::Node::Text(text)] = tree.root().children() else {
                panic!("missing reference text: {content}");
            };
            let mut clusters = Vec::new();
            let mut used_fallback = false;
            for glyph in text
                .layouted()
                .iter()
                .flat_map(|span| &span.positioned_glyphs)
            {
                assert_ne!(glyph.id.0, 0, "reference missing glyph: {content}");
                let face = tree.fontdb().face(glyph.font).unwrap();
                used_fallback |= !face.families.iter().any(|(name, _)| name == "Georgia");
                // Additional glyphs in one cluster may carry an empty source span.
                if !glyph.text.is_empty() {
                    clusters.push(glyph.text.as_str());
                }
            }
            assert!(used_fallback, "fixture must exercise fallback: {content}");
            let mut clusters = clusters.into_iter();
            for (logical, direction) in runs {
                let mut remaining = *logical;
                while !remaining.is_empty() {
                    let cluster = clusters.next().expect("incomplete reference run");
                    remaining = match direction {
                        Ltr => remaining.strip_prefix(cluster),
                        Rtl => remaining.strip_suffix(cluster),
                    }
                    .unwrap_or_else(|| {
                        panic!("unexpected cluster {cluster:?} for {remaining:?} in {content}")
                    });
                }
            }
            assert_eq!(clusters.next(), None, "extra reference clusters: {content}");

            let mut expected = Pixmap::new(300, 100).unwrap();
            resvg::render(&tree, Transform::identity(), &mut expected.as_mut());
            assert!(
                expected.pixels().iter().any(|p| p.alpha() != 0),
                "{content}"
            );
            let scene = prepare(source.into_bytes(), &config).unwrap();
            let [label] = scene.texts() else {
                panic!("expected one text label: {content}");
            };
            assert_eq!(label.text, content);
            let actual = scene.text(label).unwrap().coverage().unwrap();
            assert!(
                actual.data() == expected.data(),
                "full run pixels differ: {content}"
            );
        }
        fs::remove_dir_all(directory).unwrap();
    }
}
