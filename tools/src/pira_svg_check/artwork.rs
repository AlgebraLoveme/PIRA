//! Admitted SVG and its checked renderer representations. No unchecked byte constructor.
use crate::{
    GuardError, style,
    xml::{self, ElementMeta, Variant},
};
pub(crate) mod renderer;

pub(super) struct AnnotatedArtwork {
    pub(super) has_scene_reference: bool,
    pub(super) source: Artwork,
    pub(super) texts: Vec<ElementMeta>,
    pub(super) candidates: Vec<ElementMeta>,
}

pub(super) struct Artwork(Vec<u8>);

impl Artwork {
    pub(super) fn admit(source: Vec<u8>) -> Result<Self, GuardError> {
        xml::validate_resources(&source)?;
        Ok(Self(source))
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(super) fn normalized(&self) -> Result<Self, GuardError> {
        style::normalize(&self.0).map(Self)
    }

    pub(super) fn annotated(&self) -> Result<AnnotatedArtwork, GuardError> {
        let annotated = xml::annotate(&self.0)?;
        Ok(AnnotatedArtwork {
            has_scene_reference: annotated.has_scene_reference,
            source: Self(annotated.source),
            texts: annotated.texts,
            candidates: annotated.candidates,
        })
    }

    pub(super) fn rewrite(&self, key: &str, variant: Variant) -> Result<Self, GuardError> {
        xml::rewrite(&self.0, key, variant).map(Self)
    }
}

pub(super) fn reference_depth(source: &[u8], parent_depth: usize) -> Result<usize, GuardError> {
    xml::normalized_reference_depth(&style::normalize(source)?, parent_depth)
}

#[derive(Clone, Copy)]
struct DocumentDepth {
    render: usize,
    embedded: usize,
}

struct RenderDocument {
    source: Vec<u8>,
    depth: DocumentDepth,
}

impl RenderDocument {
    fn root(input: &Artwork) -> Result<Self, GuardError> {
        let source = input.as_bytes();
        let structural = xml::render_depth(source, 0)?;
        Self::after_structure(source, structural, 0, 0)
    }

    fn embedded(source: &[u8], parent: DocumentDepth) -> Result<Self, GuardError> {
        if parent.embedded >= 4 {
            return Err(GuardError(
                "SVG exceeds the embedded SVG nesting limit (4)".into(),
            ));
        }
        let structural = xml::render_depth(source, parent.render)?;
        xml::validate_resources(source)?;
        Self::after_structure(source, structural, parent.render, parent.embedded + 1)
    }

    fn into_bytes(self) -> Vec<u8> {
        self.source
    }

    fn after_structure(
        source: &[u8],
        structural: usize,
        parent_depth: usize,
        embedded: usize,
    ) -> Result<Self, GuardError> {
        let render = structural.max(reference_depth(source, parent_depth)?);
        Ok(Self {
            source: xml::renderer_source(source)?,
            depth: DocumentDepth { render, embedded },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_admission_checks_resources_before_rendering() {
        let valid = b"<svg xmlns='http://www.w3.org/2000/svg'><use href='#local'/></svg>";
        assert_eq!(Artwork::admit(valid.to_vec()).unwrap().as_bytes(), valid);
        let external = b"<svg xmlns='http://www.w3.org/2000/svg'><use href='external.svg'/></svg>";
        let error = Artwork::admit(external.to_vec())
            .err()
            .expect("external reference was admitted");
        assert!(error.to_string().contains("external"), "{error}");
    }
}
