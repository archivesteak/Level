//! Palettes: token → colour maps.

use std::sync::Arc;

use crate::Color;

/// A palette: colour tokens (`@name` in expressions) mapped to colours.
///
/// Palettes from the same style share their token table, so cloning one and blending two ([`Palette::lerp`]) are
/// cheap: that is what an animated theme switch does every frame. Lookups by name are binary searches, and compiled
/// expressions remember each token's index, so reading `@water` is usually a single array access.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Palette {
    /// Token names, sorted and unique.
    names: Arc<[Box<str>]>,
    /// Colours, parallel to `names`.
    colors: Vec<Color>,
}

impl Palette {
    /// An empty palette.
    pub fn new() -> Palette {
        Palette::default()
    }

    /// Builds a palette over a shared, sorted, deduplicated token table.
    pub(crate) fn from_parts(names: Arc<[Box<str>]>, colors: Vec<Color>) -> Palette {
        debug_assert_eq!(names.len(), colors.len());
        Palette { names, colors }
    }

    /// The number of tokens.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether the palette has no tokens.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The colour of `token` (without the `@`).
    pub fn get(&self, token: &str) -> Option<Color> {
        self.index_of(token).map(|i| self.colors[i])
    }

    /// Whether `token` (without the `@`) is in the palette.
    pub fn contains(&self, token: &str) -> bool {
        self.index_of(token).is_some()
    }

    /// Sets the colour of `token`, adding it if needed.
    pub fn set(&mut self, token: &str, color: Color) {
        match self.names.binary_search_by(|name| (**name).cmp(token)) {
            Ok(i) => self.colors[i] = color,
            Err(i) => {
                let mut names = self.names.to_vec();
                names.insert(i, token.into());
                self.names = names.into();
                self.colors.insert(i, color);
            }
        }
    }

    /// The tokens and their colours, sorted by token.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, Color)> + '_ {
        self.names.iter().map(|name| &**name).zip(self.colors.iter().copied())
    }

    /// Blends two palettes: `a` at `t = 0`, `b` at `t = 1`, colour by colour in sRGB. A token that only one palette
    /// has keeps that palette's colour.
    ///
    /// Palettes of the same style share their token table, which makes this a single pass without lookups.
    pub fn lerp(a: &Palette, b: &Palette, t: f32) -> Palette {
        if Arc::ptr_eq(&a.names, &b.names) || a.names == b.names {
            let colors = a.colors.iter().zip(&b.colors).map(|(x, y)| x.lerp(*y, t)).collect();
            return Palette { names: a.names.clone(), colors };
        }
        let mut out = a.clone();
        for (name, color) in b.iter() {
            match a.get(name) {
                Some(from) => out.set(name, from.lerp(color, t)),
                None => out.set(name, color),
            }
        }
        out
    }

    /// The position of `token` (without the `@`) in name order: its index in [`iter`](Self::iter). Every theme of a
    /// style has the same tokens, so positions are the same in all of them.
    pub fn position(&self, token: &str) -> Option<usize> {
        self.index_of(token)
    }

    /// Looks a token up by the index a compiled expression remembered, checking the name, and falls back to a search.
    pub(crate) fn lookup(&self, token: &str, index_hint: u32) -> Option<Color> {
        self.position_hinted(token, index_hint).map(|i| self.colors[i])
    }

    /// [`position`](Self::position), trying the index a compiled expression remembered first.
    pub(crate) fn position_hinted(&self, token: &str, index_hint: u32) -> Option<usize> {
        if let Ok(i) = usize::try_from(index_hint)
            && let Some(name) = self.names.get(i)
            && **name == *token
        {
            return Some(i);
        }
        self.index_of(token)
    }

    /// The shared token table.
    pub(crate) fn names(&self) -> &Arc<[Box<str>]> {
        &self.names
    }

    fn index_of(&self, token: &str) -> Option<usize> {
        self.names.binary_search_by(|name| (**name).cmp(token)).ok()
    }
}

impl<S: AsRef<str>> FromIterator<(S, Color)> for Palette {
    /// Builds a palette; later entries win over earlier ones with the same token.
    fn from_iter<I: IntoIterator<Item = (S, Color)>>(iter: I) -> Palette {
        let mut entries: Vec<(Box<str>, Color)> = iter.into_iter().map(|(n, c)| (n.as_ref().into(), c)).collect();
        // A stable sort keeps insertion order among equal names; keep the last of each run.
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut deduped: Vec<(Box<str>, Color)> = Vec::with_capacity(entries.len());
        for entry in entries {
            match deduped.last_mut() {
                Some(last) if last.0 == entry.0 => *last = entry,
                _ => deduped.push(entry),
            }
        }
        let (names, colors): (Vec<Box<str>>, Vec<Color>) = deduped.into_iter().unzip();
        Palette { names: names.into(), colors }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_get_set() {
        let mut p: Palette =
            [("water", Color::WHITE), ("land", Color::BLACK), ("water", Color::TRANSPARENT)].into_iter().collect();
        assert_eq!(p.len(), 2);
        assert_eq!(p.get("water"), Some(Color::TRANSPARENT));
        assert_eq!(p.iter().map(|(n, _)| n).collect::<Vec<_>>(), ["land", "water"]);
        p.set("road", Color::WHITE);
        p.set("land", Color::WHITE);
        assert_eq!(p.get("road"), Some(Color::WHITE));
        assert_eq!(p.get("land"), Some(Color::WHITE));
        assert_eq!(p.lookup("road", 1), Some(Color::WHITE));
        assert_eq!(p.lookup("road", 0), Some(Color::WHITE));
        assert_eq!(p.lookup("road", u32::MAX), Some(Color::WHITE));
        assert_eq!(p.lookup("nope", 0), None);
        assert!(!p.contains("nope") && p.contains("water"));
        assert_eq!((p.position("land"), p.position("road"), p.position("water")), (Some(0), Some(1), Some(2)));
        assert_eq!((p.position_hinted("water", 0), p.position_hinted("nope", 0)), (Some(2), None));
    }

    #[test]
    fn lerp_shared_and_distinct() {
        let a: Palette = [("x", Color::BLACK), ("y", Color::WHITE)].into_iter().collect();
        let mut b = a.clone();
        b.colors[0] = Color::WHITE;
        let mid = Palette::lerp(&a, &b, 0.5);
        assert_eq!(mid.get("x"), Some(Color::new(0.5, 0.5, 0.5, 1.0)));
        assert!(Arc::ptr_eq(&mid.names, &a.names));

        let c: Palette = [("x", Color::WHITE), ("z", Color::WHITE)].into_iter().collect();
        let mixed = Palette::lerp(&a, &c, 0.5);
        assert_eq!(mixed.get("x"), Some(Color::new(0.5, 0.5, 0.5, 1.0)));
        assert_eq!(mixed.get("y"), Some(Color::WHITE));
        assert_eq!(mixed.get("z"), Some(Color::WHITE));
    }
}
