//! Runtime editing: adding, removing and changing layers and sources while a style is in use.

use std::collections::BTreeMap;

use crate::diag::{Diagnostic, DiagnosticKind, Severity, StyleError};
use crate::layers::LayerKind;
use crate::model::{Layer, Source, Style};
use crate::parse::{
    Applied, apply_key, compile_filter_text, layer_id, parse_json, parse_layer, parse_source, validate_layer,
};
use crate::reader::{Env, Reader, SourceShape, span};
use crate::suggest::did_you_mean;

/// What a runtime edit changed, so the renderer can redo as little as possible. See `docs/STYLE.md` §13.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StyleChange {
    /// Nothing changed (the value was already set).
    None,
    /// Only paint values of the layer changed: update its uniforms; no tile work.
    Paint {
        /// The layer id.
        layer: String,
    },
    /// Rebuild the layer's tile buckets: a layout property, the filter, the zoom range, `visible`, or a paint value
    /// stored per feature changed.
    Layout {
        /// The layer id.
        layer: String,
    },
    /// A layer was added at `index`: build its buckets.
    LayerAdded {
        /// The layer id.
        layer: String,
        /// Its position in the layer list.
        index: usize,
    },
    /// A layer was removed from `index`: drop its buckets.
    LayerRemoved {
        /// The layer id.
        layer: String,
        /// Its former position.
        index: usize,
    },
    /// A source was added; nothing uses it yet.
    SourceAdded {
        /// The source id.
        source: String,
    },
    /// A source was removed: drop its tiles.
    SourceRemoved {
        /// The source id.
        source: String,
    },
}

/// How much work a [`StyleChange`] needs, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rebuild {
    /// Nothing.
    None,
    /// Redraw with new uniforms (or without a layer).
    Paint,
    /// Rebuild one layer's buckets.
    Layout,
    /// Load or drop a source's tiles.
    Source,
}

impl StyleChange {
    /// How much work the change needs.
    pub fn rebuild(&self) -> Rebuild {
        match self {
            StyleChange::None => Rebuild::None,
            StyleChange::Paint { .. } | StyleChange::LayerRemoved { .. } => Rebuild::Paint,
            StyleChange::Layout { .. } | StyleChange::LayerAdded { .. } => Rebuild::Layout,
            StyleChange::SourceAdded { .. } | StyleChange::SourceRemoved { .. } => Rebuild::Source,
        }
    }

    /// The layer the change is about, if any.
    pub fn layer(&self) -> Option<&str> {
        match self {
            StyleChange::Paint { layer }
            | StyleChange::Layout { layer }
            | StyleChange::LayerAdded { layer, .. }
            | StyleChange::LayerRemoved { layer, .. } => Some(layer),
            _ => None,
        }
    }
}

/// An error about the edit itself (not about JSON text), such as an unknown layer id.
fn edit_error(kind: DiagnosticKind, path: String, message: String, hint: Option<String>) -> StyleError {
    StyleError::new(
        vec![Diagnostic {
            severity: Severity::Error,
            kind,
            message,
            hint,
            path,
            layer: None,
            span: 0..0,
            line: 1,
            column: 1,
        }],
        "",
    )
}

fn unknown_layer(style: &Style, id: &str) -> StyleError {
    let hint =
        did_you_mean(id, style.layers.iter().map(|l| l.id.as_str())).map(|best| format!("did you mean \"{best}\"?"));
    edit_error(DiagnosticKind::UnknownLayer, "layers".into(), format!("there is no layer \"{id}\""), hint)
}

impl Style {
    /// What layers can refer to.
    pub(crate) fn env(&self) -> Env {
        Env {
            palette: Some(self.colors.names().clone()),
            fonts: self.fonts.keys().cloned().collect(),
            sources: self
                .sources
                .iter()
                .map(|(id, s)| {
                    (
                        id.clone(),
                        if matches!(s, Source::Vector(_)) { SourceShape::Vector } else { SourceShape::GeoJson },
                    )
                })
                .collect(),
        }
    }

    /// Finishes an edit: keeps warnings, or fails with every diagnostic.
    fn finish(&mut self, r: Reader<'_>) -> Result<(), StyleError> {
        if r.has_errors() {
            return Err(StyleError::new(r.diagnostics, r.src));
        }
        self.warnings.extend(r.diagnostics);
        Ok(())
    }

    /// Adds a layer from JSONC, below the layer `before`, or on top when `before` is `None`.
    ///
    /// The layer is validated exactly as in a style document.
    ///
    /// # Errors
    ///
    /// When `before` isn't a layer (`unknown-layer`), the id is taken (`duplicate-layer-id`), or the layer is invalid.
    /// Positions in the error point into `json`. The style is unchanged.
    pub fn add_layer_json(&mut self, json: &str, before: Option<&str>) -> Result<StyleChange, StyleError> {
        let index = match before {
            Some(id) => self.layer_index(id).ok_or_else(|| unknown_layer(self, id))?,
            None => self.layers.len(),
        };
        let mut r = Reader::new(json, self.env());
        r.set_path_root("layers", index);
        let Some(value) = parse_json(&mut r, "layer") else { return Err(StyleError::new(r.diagnostics, json)) };
        let layer = parse_layer(&mut r, &value);
        if let Some((id, id_range)) = layer_id(&value)
            && self.layer(id).is_some()
        {
            r.layer = Some(id.to_string());
            r.at_key("id", |r| {
                r.error(DiagnosticKind::DuplicateLayerId, id_range, format!("there is already a layer \"{id}\""))
                    .hint =
                    Some("layer ids must be unique; remove the existing layer first, or pick another id".into());
            });
        }
        let layer = match layer {
            Some((layer, _)) if !r.has_errors() => layer,
            _ => return Err(StyleError::new(r.diagnostics, json)),
        };
        self.finish(r)?;
        let id = layer.id.clone();
        self.layers.insert(index, layer);
        Ok(StyleChange::LayerAdded { layer: id, index })
    }

    /// Removes a layer.
    ///
    /// # Errors
    ///
    /// When there is no layer `id` (`unknown-layer`, with a suggestion).
    pub fn remove_layer(&mut self, id: &str) -> Result<StyleChange, StyleError> {
        let index = self.layer_index(id).ok_or_else(|| unknown_layer(self, id))?;
        self.layers.remove(index);
        Ok(StyleChange::LayerRemoved { layer: id.to_string(), index })
    }

    /// Sets a layer property (or common field) from a JSON value; `null` resets it to its default.
    ///
    /// `name` is any layer key except `id`, `type` and `source`; nested keys use dots (`text_background.radius`).
    /// Unlike in a style document, an unknown `name` is an error.
    ///
    /// ```
    /// use level_style::{Style, StyleChange};
    /// let mut style = Style::from_jsonc(r#"{ "version": 1, "sources": { "s": { "type": "geojson", "data": "x.json" } },
    ///   "layers": [{ "id": "roads", "type": "line", "source": "s" }] }"#)?;
    /// let change = style.set_layer_property("roads", "color", serde_json::json!("#ff0000"))?;
    /// assert_eq!(change, StyleChange::Paint { layer: "roads".into() });
    /// let change = style.set_layer_property("roads", "width", serde_json::json!("get('lanes') * 2"))?;
    /// assert_eq!(change, StyleChange::Layout { layer: "roads".into() }); // stored per feature
    /// # Ok::<(), level_style::StyleError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// When the layer doesn't exist, `name` isn't a key of this layer type (`unknown-key`), or the value is invalid
    /// for it. Positions in the error point into the JSON text of `value`. The style is unchanged.
    pub fn set_layer_property(
        &mut self,
        layer_id: &str,
        name: &str,
        value: serde_json::Value,
    ) -> Result<StyleChange, StyleError> {
        let index = self.layer_index(layer_id).ok_or_else(|| unknown_layer(self, layer_id))?;
        if name == "source" {
            return Err(edit_error(
                DiagnosticKind::InvalidValue,
                format!("layers[{index}].source"),
                "a layer's `source` can't be changed".into(),
                Some("remove the layer and add it again with the new source".into()),
            ));
        }
        let text = value.to_string();
        let mut r = Reader::new(&text, self.env());
        r.set_path_root("layers", index);
        r.layer = Some(layer_id.to_string());
        r.strict_keys = true;
        let Some(json) = parse_json(&mut r, "value") else { return Err(StyleError::new(r.diagnostics, &text)) };
        let mut layer = self.layers[index].clone();
        r.layer_type = Some(layer.layer_type().as_str());
        let applied = apply_key(&mut r, &mut layer, name, 0..0, &json, None);
        let mut ranges = BTreeMap::new();
        if let Applied::Set { canonical, .. } = applied {
            ranges.insert(canonical, span(&json));
        }
        let checked = r.diagnostics.len();
        validate_layer(&mut r, &layer, &ranges, span(&json));
        if draws_nothing(&self.layers[index]) {
            // The layer was warned about when it was added; don't repeat that for every edit.
            let tail = r.diagnostics.split_off(checked);
            r.diagnostics.extend(tail.into_iter().filter(|d| d.is_error() || d.kind != DiagnosticKind::NoEffect));
        }
        self.finish(r)?;
        let change = match applied {
            Applied::Set { changed: false, .. } => StyleChange::None,
            Applied::Set { paint_only: true, .. } => StyleChange::Paint { layer: layer_id.to_string() },
            Applied::Set { .. } => StyleChange::Layout { layer: layer_id.to_string() },
            // Unknown and invalid values reported errors, so `finish` returned early.
            Applied::Unknown | Applied::Invalid => StyleChange::None,
        };
        self.layers[index] = layer;
        Ok(change)
    }

    /// Sets a layer's filter from expression text; an empty string removes the filter.
    ///
    /// # Errors
    ///
    /// When the layer doesn't exist or is a background layer, or the filter doesn't compile to a Bool that depends
    /// only on zoom and feature data. Positions in the error point into `filter`. The style is unchanged.
    pub fn set_filter(&mut self, layer_id: &str, filter: &str) -> Result<StyleChange, StyleError> {
        let index = self.layer_index(layer_id).ok_or_else(|| unknown_layer(self, layer_id))?;
        let layer_type = self.layers[index].layer_type();
        if !layer_type.has_features() {
            return Err(edit_error(
                DiagnosticKind::SourceLayer,
                format!("layers[{index}].filter"),
                "background layers don't take a filter".into(),
                None,
            ));
        }
        let new = if filter.trim().is_empty() {
            None
        } else {
            let mut r = Reader::new(filter, self.env());
            r.set_path_root("layers", index);
            r.layer = Some(layer_id.to_string());
            r.layer_type = Some(layer_type.as_str());
            let expression = r.at_key("filter", |r| compile_filter_text(r));
            self.finish(r)?;
            expression.filter(|e| e.constant_value() != Some(&crate::Value::Bool(true)))
        };
        let layer = &mut self.layers[index];
        if layer.filter == new {
            return Ok(StyleChange::None);
        }
        layer.filter = new;
        Ok(StyleChange::Layout { layer: layer_id.to_string() })
    }

    /// Adds a source from JSONC.
    ///
    /// # Errors
    ///
    /// When `id` is empty or already taken, or the source is invalid (positions point into `json`). The style is
    /// unchanged.
    pub fn add_source_json(&mut self, id: &str, json: &str) -> Result<StyleChange, StyleError> {
        if self.sources.contains_key(id) {
            return Err(edit_error(
                DiagnosticKind::InvalidValue,
                format!("sources.{id}"),
                format!("there is already a source \"{id}\""),
                Some("remove it first (after removing the layers that use it), or pick another id".into()),
            ));
        }
        if id.is_empty() {
            return Err(edit_error(
                DiagnosticKind::InvalidValue,
                "sources".into(),
                "source ids must not be empty".into(),
                None,
            ));
        }
        let mut r = Reader::new(json, self.env());
        let source =
            r.at_key("sources", |r| r.at_key(id, |r| parse_json(r, "source").and_then(|v| parse_source(r, &v))));
        let source = match source {
            Some(source) if !r.has_errors() => source,
            _ => return Err(StyleError::new(r.diagnostics, json)),
        };
        self.finish(r)?;
        self.sources.insert(id.to_string(), source);
        Ok(StyleChange::SourceAdded { source: id.to_string() })
    }

    /// Removes a source.
    ///
    /// # Errors
    ///
    /// When there is no source `id`, or layers still use it (the error names them). The style is unchanged.
    pub fn remove_source(&mut self, id: &str) -> Result<StyleChange, StyleError> {
        if !self.sources.contains_key(id) {
            let hint =
                did_you_mean(id, self.sources.keys().map(String::as_str)).map(|b| format!("did you mean \"{b}\"?"));
            return Err(edit_error(
                DiagnosticKind::UnknownSource,
                "sources".into(),
                format!("there is no source \"{id}\""),
                hint,
            ));
        }
        let users: Vec<String> = self.layers_using_source(id).map(|l| format!("\"{}\"", l.id)).collect();
        if !users.is_empty() {
            return Err(edit_error(
                DiagnosticKind::InvalidValue,
                format!("sources.{id}"),
                format!(
                    "source \"{id}\" is used by {} {}",
                    if users.len() == 1 { "layer" } else { "layers" },
                    users.join(", ")
                ),
                Some("remove those layers first".into()),
            ));
        }
        self.sources.remove(id);
        Ok(StyleChange::SourceRemoved { source: id.to_string() })
    }
}

/// Whether a symbol layer has neither text nor icon, which `validate_layer` warns about.
fn draws_nothing(layer: &Layer) -> bool {
    matches!(&layer.kind, LayerKind::Symbol(symbol) if symbol.layout.text.is_none() && symbol.layout.icon.is_none())
}
