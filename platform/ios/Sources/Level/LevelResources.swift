import CoreGraphics
import Foundation
import LevelCore
import UIKit

/// Why Level refused a font, icon or style.
public struct LevelError: Error, CustomStringConvertible, Sendable {
    public let description: String
}

/// An icon drawn from SVG path data, for `LevelEngine.addIcon(_:vector:sdf:)`. It's drawn at the screen's exact scale,
/// so it's sharp at any size.
///
/// `viewBox` is the area of path coordinates shown (an SVG `viewBox`), stretched over `size` (in points). `paths` are
/// drawn bottom to top.
public struct LevelVectorIcon: Hashable, Sendable {
    public var size: CGSize
    public var viewBox: CGRect
    public var paths: [LevelVectorPath]

    public init(size: CGSize, viewBox: CGRect, paths: [LevelVectorPath]) {
        self.size = size
        self.viewBox = viewBox
        self.paths = paths
    }

    public func hash(into hasher: inout Hasher) {
        for value in [size.width, size.height, viewBox.minX, viewBox.minY, viewBox.width, viewBox.height] {
            hasher.combine(value)
        }
        hasher.combine(paths)
    }
}

/// One path of a `LevelVectorIcon`: SVG path data (`data`, the `d` attribute) in view box coordinates, filled with
/// `fill` (nil: not filled; `evenOdd` picks the even-odd rule) and outlined with `stroke`, `strokeWidth` view box units
/// wide (`roundStroke`: round caps and joins).
// Unchecked: `UIColor` is immutable, and safe to share between threads.
public struct LevelVectorPath: Hashable, @unchecked Sendable {
    public var data: String
    public var fill: UIColor?
    public var evenOdd: Bool
    public var stroke: UIColor?
    public var strokeWidth: CGFloat
    public var roundStroke: Bool

    public init(_ data: String, fill: UIColor? = .black, evenOdd: Bool = false, stroke: UIColor? = nil,
                strokeWidth: CGFloat = 0, roundStroke: Bool = false) {
        self.data = data
        self.fill = fill
        self.evenOdd = evenOdd
        self.stroke = stroke
        self.strokeWidth = strokeWidth
        self.roundStroke = roundStroke
    }
}

extension LevelEngine {
    /// Adds a font file (TrueType or OpenType) for every map, and returns its full name ("Family Style"), which styles
    /// name in their `fonts` stacks. A font with the name of one already added, the built-in Noto Sans included,
    /// replaces it. Labels already shown are laid out again with it.
    @discardableResult
    public func addFont(_ data: Data) throws -> String {
        var error: UnsafeMutablePointer<CChar>?
        let name = data.withUnsafeBytes { bytes in
            lvl_engine_add_font(handle, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, &error)
        }
        guard let name else { throw LevelError(taking: error) }
        defer { lvl_string_free(name) }
        return String(cString: name)
    }

    /// Adds the font file at `url`; see `addFont(_:)`.
    @discardableResult
    public func addFont(contentsOf url: URL) throws -> String {
        try addFont(Data(contentsOf: url))
    }

    /// The full names of the fonts styles can use: the built-in Noto Sans Regular, Medium and Bold, then those added.
    public var fonts: [String] {
        guard let list = lvl_engine_fonts(handle) else { return [] }
        defer { lvl_string_free(list) }
        return String(cString: list).split(separator: "\n").map(String.init)
    }

    /// Registers `image` as the icon `name`, replacing any icon of that name, for every map. A style shows it with
    /// `"icon": "'name'"` (or an expression picking names per feature), so anything the app can draw works as a marker.
    /// Its size in points is the image's size.
    ///
    /// An `sdf` icon keeps only the image's shape (its alpha), which the style tints with `icon_color` and can outline
    /// with a halo.
    public func addIcon(_ name: String, image: UIImage, sdf: Bool = false) throws {
        guard let (pixels, width, height) = premultipliedPixels(of: image) else {
            throw LevelError(description: "the image has no pixels")
        }
        var error: UnsafeMutablePointer<CChar>?
        let added = pixels.withUnsafeBufferPointer { buffer in
            var native = LvlIconImage(
                width: UInt32(width), height: UInt32(height), pixels: buffer.baseAddress,
                premultiplied: true, pixel_ratio: Float(image.scale)
            )
            return name.withCString { lvl_engine_add_icon(handle, $0, &native, sdf, &error) }
        }
        guard added else { throw LevelError(taking: error) }
    }

    /// Registers SVG path data as the icon `name`, replacing any icon of that name, for every map. It's drawn at the
    /// screen's exact scale. An `sdf` icon keeps only the shape, which the style tints with `icon_color`.
    public func addIcon(_ name: String, vector: LevelVectorIcon, sdf: Bool = false) throws {
        let data = vector.paths.map { strdup($0.data) }
        defer { data.forEach { free($0) } }
        let paths = zip(vector.paths, data).map { path, text in
            LvlIconPath(
                data: text.map { UnsafePointer($0) }, fill: rgba(path.fill), filled: path.fill != nil, even_odd: path.evenOdd,
                stroke: rgba(path.stroke), stroke_width: path.stroke == nil ? 0 : Float(path.strokeWidth),
                stroke_round: path.roundStroke
            )
        }
        let box = vector.viewBox
        let viewBox: [Float] = [Float(box.minX), Float(box.minY), Float(box.width), Float(box.height)]
        var error: UnsafeMutablePointer<CChar>?
        let added = paths.withUnsafeBufferPointer { paths in
            viewBox.withUnsafeBufferPointer { viewBox in
                name.withCString {
                    lvl_engine_add_vector_icon(
                        handle, $0, Float(vector.size.width), Float(vector.size.height), viewBox.baseAddress,
                        paths.baseAddress, paths.count, sdf, &error
                    )
                }
            }
        }
        guard added else { throw LevelError(taking: error) }
    }

    /// Registers an SVG document as the icon `name`, replacing any icon of that name, for every map: gradients,
    /// groups, opacity, clipping, masks and filters, but not text (convert it to paths). Its size is `size`, or the
    /// document's own size. Needs a Level built with SVG support (the `svg` feature).
    public func addSVGIcon(_ name: String, svg: Data, size: CGSize? = nil, sdf: Bool = false) throws {
        var error: UnsafeMutablePointer<CChar>?
        let (width, height) = (Float(size?.width ?? 0), Float(size?.height ?? 0))
        let added = svg.withUnsafeBytes { bytes in
            name.withCString {
                lvl_engine_add_svg_icon(
                    handle, $0, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, width, height, sdf, &error
                )
            }
        }
        guard added else { throw LevelError(taking: error) }
    }

    /// Removes the icon `name`. Returns whether there was one.
    @discardableResult
    public func removeIcon(_ name: String) -> Bool {
        name.withCString { lvl_engine_remove_icon(handle, $0) }
    }
}

extension LevelError {
    /// The message Level wrote to `error`, which is freed.
    init(taking error: UnsafeMutablePointer<CChar>?) {
        description = error.map { String(cString: $0) } ?? "Level refused it"
        lvl_string_free(error)
    }
}

/// `color` as `0xRRGGBBAA` in sRGB, or 0.
private func rgba(_ color: UIColor?) -> UInt32 {
    guard let color, let srgb = CGColorSpace(name: CGColorSpace.sRGB),
          let converted = color.cgColor.converted(to: srgb, intent: .defaultIntent, options: nil),
          let c = converted.components, c.count >= 4 else { return 0 }
    let byte = { (v: CGFloat) -> UInt32 in UInt32((min(max(v, 0), 1) * 255).rounded()) }
    return byte(c[0]) << 24 | byte(c[1]) << 16 | byte(c[2]) << 8 | byte(c[3])
}

/// The image's pixels, upright, as premultiplied sRGB RGBA, with its pixel size.
private func premultipliedPixels(of image: UIImage) -> ([UInt8], Int, Int)? {
    // Images that aren't upright bitmaps (rotated photos, CIImage-backed) are drawn upright first.
    let upright: CGImage?
    if image.imageOrientation == .up, let cgImage = image.cgImage {
        upright = cgImage
    } else {
        let format = UIGraphicsImageRendererFormat()
        format.scale = image.scale
        format.opaque = false
        upright = UIGraphicsImageRenderer(size: image.size, format: format).image { _ in image.draw(at: .zero) }.cgImage
    }
    guard let cgImage = upright, cgImage.width > 0, cgImage.height > 0,
          let srgb = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
    let (width, height) = (cgImage.width, cgImage.height)
    var pixels = [UInt8](repeating: 0, count: width * height * 4)
    let bitmapInfo = CGImageAlphaInfo.premultipliedLast.rawValue | CGBitmapInfo.byteOrder32Big.rawValue
    let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
        guard let context = CGContext(
            data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
            space: srgb, bitmapInfo: bitmapInfo
        ) else { return false }
        context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        return true
    }
    return drawn ? (pixels, width, height) : nil
}
