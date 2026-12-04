import Foundation
import LevelCore
import os
import UIKit

// Runtime style editing (Level's `docs/STYLE.md` §13) and GeoJSON data.
//
// Edits change the style the map shows now, redoing as little as they need: a paint value fades to its new value with
// no tile work, and a layout change rebuilds that layer alone while the old version keeps drawing. Each edit is checked
// at once, exactly as the same content in a style document. A new `style` drops every edit; a `LevelMap`'s
// `LevelGeoJSONSource`s and `LevelStyleLayer`s are applied to the new style again.

/// Why a style edit wasn't made: every problem found, with positions and hints, as a style document gets them. The
/// style is as it was.
public struct LevelStyleError: Error, CustomStringConvertible, Sendable {
    public let message: String

    public var description: String { message }
}

/// A layer property's value (`LevelMapView.setLayerProperty`): a number, a boolean, a string (a colour such as
/// `"#ff0000"`, or an expression such as `"get('lanes') * 2"`), a list, or `nil` to reset the property to its default.
/// Literals work: `2.5`, `true`, `"#ff0000"`, `[2, 1]`, `nil`; `.color(_:)` takes a `UIColor`.
public enum LevelStyleValue: Hashable, Sendable, ExpressibleByNilLiteral, ExpressibleByBooleanLiteral,
    ExpressibleByIntegerLiteral, ExpressibleByFloatLiteral, ExpressibleByStringLiteral, ExpressibleByArrayLiteral {
    case null
    case bool(Bool)
    case number(Double)
    case string(String)
    case array([LevelStyleValue])

    public init(nilLiteral: ()) { self = .null }
    public init(booleanLiteral value: Bool) { self = .bool(value) }
    public init(integerLiteral value: Int) { self = .number(Double(value)) }
    public init(floatLiteral value: Double) { self = .number(value) }
    public init(stringLiteral value: String) { self = .string(value) }
    public init(arrayLiteral elements: LevelStyleValue...) { self = .array(elements) }

    /// `color` as a style colour: `#rrggbbaa` in sRGB.
    public static func color(_ color: UIColor) -> LevelStyleValue {
        let (r, g, b, a) = srgb(color)
        let byte = { (c: Float) in Int((min(max(c, 0), 1) * 255).rounded()) }
        return .string(String(format: "#%02lx%02lx%02lx%02lx", byte(r), byte(g), byte(b), byte(a)))
    }

    /// As JSON text; nil if a number in it isn't finite.
    var json: String? {
        switch self {
        case .null:
            return "null"
        case .bool(let value):
            return value ? "true" : "false"
        case .number(let value):
            return value.isFinite ? "\(value)" : nil
        case .string(let value):
            return jsonString(value)
        case .array(let values):
            var parts: [String] = []
            for value in values {
                guard let part = value.json else { return nil }
                parts.append(part)
            }
            return "[" + parts.joined(separator: ", ") + "]"
        }
    }
}

/// `string` as a JSON string.
private func jsonString(_ string: String) -> String {
    var out = "\""
    for scalar in string.unicodeScalars {
        switch scalar {
        case "\"": out += "\\\""
        case "\\": out += "\\\\"
        case "\n": out += "\\n"
        case "\r": out += "\\r"
        case "\t": out += "\\t"
        case _ where scalar.value < 0x20: out += String(format: "\\u%04x", scalar.value)
        default: out.unicodeScalars.append(scalar)
        }
    }
    return out + "\""
}

extension LevelMapView {
    // MARK: Style editing

    /// Adds a layer from JSONC: a layer object as in a style's `layers` (see Level's `docs/STYLE.md`). It goes below
    /// the layer `before`, or on top. The tiles in view build it alone.
    ///
    /// Throws when the layer is invalid, its id is taken or `before` isn't a layer; the style is then unchanged.
    public func addLayer(_ json: String, below before: String? = nil) throws {
        try edit { error in
            json.withCString { json in
                withOptionalCString(before) { before in lvl_map_add_layer(handle.pointer, json, before, error) }
            }
        }
    }

    /// Removes the layer `id`. Nothing is rebuilt. Throws when there's no such layer.
    public func removeLayer(_ id: String) throws {
        try edit { error in id.withCString { lvl_map_remove_layer(handle.pointer, $0, error) } }
    }

    /// Sets the property `name` of layer `layer` (any layer key but `id`, `type` and `source`; nested keys use dots, as
    /// in `text_background.radius`) to `value`; `nil` resets it to its default. A paint value fades from the old one
    /// over the layer's `transition`; other changes rebuild the layer alone.
    ///
    /// Throws when the layer doesn't exist, it has no such property, or the value is invalid for it.
    public func setLayerProperty(_ name: String, of layer: String, to value: LevelStyleValue) throws {
        guard let json = value.json else {
            throw LevelStyleError(message: "style values are finite numbers: \(value)")
        }
        try edit { error in
            layer.withCString { layer in
                name.withCString { name in
                    json.withCString { lvl_map_set_layer_property(handle.pointer, layer, name, $0, error) }
                }
            }
        }
    }

    /// Sets the filter of layer `layer` from expression text, such as `class == 'park'`; nil or empty removes it.
    ///
    /// Throws when the layer doesn't exist or is a background, or the filter is invalid.
    public func setFilter(_ filter: String?, of layer: String) throws {
        try edit { error in
            layer.withCString { layer in
                withOptionalCString(filter) { lvl_map_set_filter(handle.pointer, layer, $0, error) }
            }
        }
    }

    /// Adds the source `id` from JSONC: a source object as in a style's `sources` (vector tiles, or GeoJSON). It loads
    /// nothing until a layer draws it.
    ///
    /// Throws when the id is taken or the source is invalid.
    public func addSource(_ id: String, json: String) throws {
        try edit { error in
            id.withCString { id in json.withCString { lvl_map_add_source(handle.pointer, id, $0, error) } }
        }
    }

    /// Removes the source `id`, and its tiles. Throws when there's no such source, or layers still draw it.
    public func removeSource(_ id: String) throws {
        try edit { error in id.withCString { lvl_map_remove_source(handle.pointer, $0, error) } }
    }

    /// Replaces the data of the GeoJSON source `source` with `data`, GeoJSON text as UTF-8 (a FeatureCollection, a
    /// Feature or a geometry). It's parsed on a worker, and the map shows the old data until the new data's tiles are
    /// ready. Bad data, or a source the style doesn't have, is logged, and the old data keeps showing.
    public func setGeoJSON(_ data: Data, source: String) {
        source.withCString { source in
            data.withUnsafeBytes { bytes in
                let pointer = bytes.baseAddress?.assumingMemoryBound(to: UInt8.self)
                lvl_map_set_geojson(handle.pointer, source, pointer, bytes.count)
            }
        }
    }

    /// `setGeoJSON(_:source:)` with GeoJSON text.
    public func setGeoJSON(_ json: String, source: String) {
        setGeoJSON(Data(json.utf8), source: source)
    }

    /// Runs `call`, a C edit that reports its errors through its argument, and throws them.
    private func edit(_ call: (UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Bool) throws {
        var error: UnsafeMutablePointer<CChar>?
        let made = withUnsafeMutablePointer(to: &error) { call($0) }
        guard !made else { return }
        let message = error.map { String(cString: $0) } ?? "the style edit couldn't be made"
        lvl_string_free(error)
        throw LevelStyleError(message: message)
    }
}

// MARK: - SwiftUI content

/// A GeoJSON source in a `LevelMap`'s content: the source `id` shows `data` (GeoJSON text as UTF-8: a
/// FeatureCollection, a Feature or a geometry) while it's in the content. A source the style doesn't have is added, and
/// removed again when it leaves the content; put the `LevelStyleLayer`s that draw it after it.
///
/// New data is parsed on a worker, and the map shows the old data until the new data's tiles are ready. Bad data is
/// logged, and the old data keeps showing. When the map's style changes, the source is added to the new style.
public struct LevelGeoJSONSource: Equatable, Sendable {
    public var id: String
    public var data: Data

    public init(_ id: String, data: Data) {
        self.id = id
        self.data = data
    }

    public init(_ id: String, json: String) {
        self.init(id, data: Data(json.utf8))
    }
}

/// A style layer in a `LevelMap`'s content: `json` (JSONC: a layer object as in a style's `layers`, see Level's
/// `docs/STYLE.md`) is on the map while it's in the content, below the layer `before` or on top. The tiles in view
/// build it alone, and a new `json` replaces it. An invalid layer is logged, and not shown. When the map's style
/// changes, the layer is added to the new style.
public struct LevelStyleLayer: Equatable, Sendable {
    public var json: String
    public var before: String?

    public init(_ json: String, below before: String? = nil) {
        self.json = json
        self.before = before
    }

    /// The layer's id, if `json` is an object with one.
    var id: String? {
        let object = try? JSONSerialization.jsonObject(with: Data(json.utf8), options: [.json5Allowed])
        return (object as? [String: Any])?["id"] as? String
    }
}

/// A GeoJSON source without data.
private let emptyGeoJSONSource = #"{ "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }"#

/// What a `LevelMap`'s content put in its view's style, to update and take away again.
struct StyleContent {
    /// The content's sources and layers as last shown, in order.
    var sources: [LevelGeoJSONSource] = []
    var layers: [(key: AnyHashable, layer: LevelStyleLayer)] = []
    /// The sources in the style, by id: the data they were given, and whether the content added them (otherwise the
    /// style has a source of that id, which keeps its own settings and takes the data).
    var shownSources: [String: (data: Data, added: Bool)] = [:]
    /// The layers in the style, by item key: what was asked for, and the id of the layer added (nil if it wasn't).
    var shownLayers: [AnyHashable: (layer: LevelStyleLayer, id: String?)] = [:]
}

extension LevelMapView {
    /// Shows a `LevelMap`'s style content: adds what's new, updates what changed, removes what went.
    func showStyleContent(sources: [LevelGeoJSONSource], layers: [(key: AnyHashable, layer: LevelStyleLayer)]) {
        var content = styleContent
        content.sources = sources
        content.layers = layers
        // Layers go first: a source can't go while layers draw it.
        let wantedLayers = Dictionary(layers.map { ($0.key, $0.layer) }, uniquingKeysWith: { first, _ in first })
        for (key, shown) in content.shownLayers where wantedLayers[key] != shown.layer {
            content.shownLayers[key] = nil
            guard let id = shown.id else { continue }
            do {
                try removeLayer(id)
            } catch {
                let message = String(describing: error)
                styleLogger.warning("layer \(id, privacy: .public) not removed:\n\(message, privacy: .public)")
            }
        }
        let wantedSources = Set(sources.map(\.id))
        for (id, shown) in content.shownSources where !wantedSources.contains(id) {
            content.shownSources[id] = nil
            guard shown.added else { continue }
            do {
                try removeSource(id)
            } catch {
                let message = String(describing: error)
                styleLogger.warning("source \(id, privacy: .public) not removed:\n\(message, privacy: .public)")
            }
        }
        for source in sources {
            if let shown = content.shownSources[source.id] {
                guard shown.data != source.data else { continue }
                content.shownSources[source.id]?.data = source.data
            } else {
                // A source of this id the style has keeps its own settings, and takes the data.
                let added = (try? addSource(source.id, json: emptyGeoJSONSource)) != nil
                content.shownSources[source.id] = (data: source.data, added: added)
            }
            setGeoJSON(source.data, source: source.id)
        }
        for (key, layer) in layers where content.shownLayers[key] == nil {
            do {
                try addLayer(layer.json, below: layer.before)
                content.shownLayers[key] = (layer: layer, id: layer.id)
            } catch {
                styleLogger.error("layer not added:\n\(String(describing: error), privacy: .public)")
                content.shownLayers[key] = (layer: layer, id: nil)
            }
        }
        styleContent = content
    }

    /// A new style is shown, without the content's sources and layers: they're added to it.
    func restoreStyleContent() {
        let (sources, layers) = (styleContent.sources, styleContent.layers)
        styleContent = StyleContent()
        showStyleContent(sources: sources, layers: layers)
    }
}
