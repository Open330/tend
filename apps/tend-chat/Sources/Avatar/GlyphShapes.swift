// Letter avatars: a character's outline in the system's heaviest rounded
// face, scaled to the avatar's unit box (centre 0,0, about ±1), plus where
// a face fits on it: the widest solid run of the glyph near its middle, so
// a "C" wears its eyes on the stroke, not in the gap.
import CoreText
import SwiftUI
#if canImport(UIKit)
import UIKit
#else
import AppKit
#endif

final class GlyphShapes: @unchecked Sendable {
    static let shared = GlyphShapes()

    struct Entry {
        /// The outline in unit coordinates, y down.
        let path: Path
        /// Where the face centres, unit coordinates.
        let face: CGPoint
        /// How wide the solid run under the face is, in units.
        let span: CGFloat
    }

    private let lock = NSLock()
    private var cache: [String: Entry] = [:]

    func entry(_ letter: String) -> Entry {
        lock.lock()
        defer { lock.unlock() }
        if let hit = cache[letter] { return hit }
        let made = Self.make(letter) ?? Self.make("T") ?? Entry(path: Path(ellipseIn: CGRect(x: -1, y: -1, width: 2, height: 2)), face: .zero, span: 1.4)
        cache[letter] = made
        return made
    }

    private static func font() -> CTFont {
        let size: CGFloat = 200
        #if canImport(UIKit)
        let base = UIFont.systemFont(ofSize: size, weight: .black)
        let font = base.fontDescriptor.withDesign(.rounded).map { UIFont(descriptor: $0, size: size) } ?? base
        #else
        let base = NSFont.systemFont(ofSize: size, weight: .black)
        let font = base.fontDescriptor.withDesign(.rounded).flatMap { NSFont(descriptor: $0, size: size) } ?? base
        #endif
        // UIFont and NSFont are toll-free bridged to CTFont.
        return unsafeBitCast(font, to: CTFont.self)
    }

    private static func make(_ letter: String) -> Entry? {
        // The rounded face has Latin and digits; for anything else (한글)
        // the system picks a font that has the character, at the same weight.
        let base = font()
        let font = CTFontCreateForString(base, letter as CFString, CFRange(location: 0, length: (letter as NSString).length))
        var characters = Array(letter.utf16.prefix(2))
        var glyphs = [CGGlyph](repeating: 0, count: characters.count)
        guard !characters.isEmpty, CTFontGetGlyphsForCharacters(font, &characters, &glyphs, characters.count), glyphs[0] != 0,
              let outline = CTFontCreatePathForGlyph(font, glyphs[0], nil) else { return nil }
        let box = outline.boundingBoxOfPath
        guard box.width > 0, box.height > 0 else { return nil }
        // Fit the taller side to 2.1 units, centred, flipped to y down.
        let scale = 2.1 / max(box.width, box.height)
        var transform = CGAffineTransform(scaleX: scale, y: -scale)
            .translatedBy(x: -box.midX, y: -box.midY)
        guard let fitted = outline.copy(using: &transform) else { return nil }
        let path = Path(fitted)
        let bounds = path.boundingRect

        // A wide solid run, preferring the upper middle (where a face
        // sits); runs wider than an eye pair score no better.
        var best = (score: -CGFloat.infinity, mid: CGPoint.zero, span: CGFloat(0))
        let step: CGFloat = 0.02
        var y = bounds.minY + bounds.height * 0.1
        while y <= bounds.minY + bounds.height * 0.75 {
            var x = bounds.minX
            var runStart: CGFloat?
            while x <= bounds.maxX + step {
                let inside = x <= bounds.maxX && path.contains(CGPoint(x: x, y: y))
                if inside, runStart == nil { runStart = x }
                if !inside, let start = runStart {
                    let span = x - step - start
                    let height = (y - bounds.minY) / bounds.height
                    let score = min(span, 1.0) - abs(height - 0.4) * 0.9
                    if score > best.score { best = (score, CGPoint(x: (start + x - step) / 2, y: y), span) }
                    runStart = nil
                }
                x += step
            }
            y += 0.04
        }
        guard best.span > 0 else { return nil }
        return Entry(path: path, face: best.mid, span: best.span)
    }
}
