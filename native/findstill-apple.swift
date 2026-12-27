import Photos
import AVFoundation
import CoreGraphics
import Foundation
import ImageIO
import NaturalLanguage
import Speech
import UniformTypeIdentifiers
import Vision

func fail(_ message: String, _ code: Int32 = 1) -> Never {
    FileHandle.standardError.write((message + "\n").data(using: .utf8)!)
    exit(code)
}

func emit(_ object: Any) {
    guard let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]) else {
        fail("Could not encode result")
    }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([10]))
}

func writeJPEG(_ image: CGImage, to url: URL) -> Bool {
    guard let destination = CGImageDestinationCreateWithURL(url as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
        return false
    }
    CGImageDestinationAddImage(destination, image, [kCGImageDestinationLossyCompressionQuality: 0.85] as CFDictionary)
    return CGImageDestinationFinalize(destination)
}

func frames(_ path: String, _ out: String, _ interval: Double, _ edge: Int, languages: [String]? = nil) async -> [String:Any] {
    try? FileManager.default.createDirectory(atPath: out, withIntermediateDirectories: true)
    var pending: [(String, Task<[RecognizedLine]?, Never>)] = []
    var pages: [String: [String: Any]] = [:]
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    guard let duration = try? await asset.load(.duration), duration.seconds.isFinite else {
        fail("Video cannot be read")
    }
    let tracks = (try? await asset.loadTracks(withMediaType: .video)) ?? []
    let audio = (try? await asset.loadTracks(withMediaType: .audio)) ?? []
    let seconds = max(0, duration.seconds)
    var times: [CMTime] = []
    var t = 0.0
    // The first sample sits slightly after zero; many clips open on a black frame.
    while t < seconds || times.isEmpty {
        times.append(CMTime(seconds: min(t == 0 ? min(0.2, seconds / 2) : t, max(0, seconds - 0.05)), preferredTimescale: 600))
        t += interval
    }
    var rows: [[String: Any]] = []
    if !tracks.isEmpty {
        let generator = AVAssetImageGenerator(asset: asset)
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: edge, height: edge)
        let tolerance = CMTime(seconds: min(0.5, interval / 4), preferredTimescale: 600)
        generator.requestedTimeToleranceBefore = tolerance
        generator.requestedTimeToleranceAfter = tolerance
        var index = 0
        for await result in generator.images(for: times) {
            index += 1
            guard let image = try? result.image else { continue }
            let actual = (try? result.actualTime.seconds) ?? result.requestedTime.seconds
            let url = URL(fileURLWithPath: out).appendingPathComponent(String(format: "frame-%06d.jpg", index))
            if writeJPEG(image, to: url) {
                // Keep at most two Vision jobs in flight. They read the original
                // decoded pixels while AVFoundation produces the next sample.
                if let languages {
                    pending.append((url.path, Task.detached { recognize(image, languages) }))
                    if pending.count == 2 {
                        let (path, job) = pending.removeFirst()
                        pages[path] = page(path, await job.value)
                    }
                }
                rows.append(["time": actual, "path": url.path, "width": image.width, "height": image.height])
            }
        }
    }
    rows.sort { ($0["time"] as! Double) < ($1["time"] as! Double) }
    var output: [String: Any] = ["schema_version": 1, "duration": seconds, "has_video": !tracks.isEmpty, "has_audio": !audio.isEmpty, "frames": rows]
    if languages != nil {
        for (path, job) in pending { pages[path] = page(path, await job.value) }
        output["pages"] = rows.compactMap { pages[$0["path"] as! String] }
    }
    return output
}

func runExport(_ session: AVAssetExportSession, to url: URL, as fileType: AVFileType) async throws {
    if #available(macOS 15.0, *) {
        try await session.export(to: url, as: fileType)
    } else {
        session.outputURL = url
        session.outputFileType = fileType
        await session.export()
        if session.status != .completed {
            throw session.error ?? NSError(domain: "findstill", code: 1)
        }
    }
}

func exportAudio(_ path: String, _ work: String) async -> URL? {
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    guard let tracks = try? await asset.loadTracks(withMediaType: .audio), !tracks.isEmpty,
          let session = AVAssetExportSession(asset: asset, presetName: AVAssetExportPresetAppleM4A) else { return nil }
    let url = URL(fileURLWithPath: work).appendingPathComponent("audio-\(UUID().uuidString).m4a")
    do { try await runExport(session, to: url, as: .m4a) } catch { return nil }
    return url
}

struct Segment { let start: Double; let end: Double; let text: String; let confidence: Double? }

#if compiler(>=6.2)
@available(macOS 26.0, *)
func transcribe(_ url: URL, _ localeID: String) async -> (String?, [Segment], String?) {
    guard let locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: localeID)) else {
        return (nil, [], "unsupported locale")
    }
    let transcriber = SpeechTranscriber(locale: locale, transcriptionOptions: [], reportingOptions: [],
                                        attributeOptions: [.audioTimeRange, .transcriptionConfidence])
    do {
        if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
            try await request.downloadAndInstall()
        }
        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let file = try AVAudioFile(forReading: url)
        let collector = Task { () throws -> [Segment] in
            var found: [Segment] = []
            for try await result in transcriber.results {
                if let segment = segment(from: result) { found.append(segment) }
            }
            return found
        }
        if let last = try await analyzer.analyzeSequence(from: file) {
            try await analyzer.finalizeAndFinish(through: last)
        } else {
            await analyzer.cancelAndFinishNow()
        }
        return (locale.identifier(.bcp47), try await collector.value, nil)
    } catch {
        return (locale.identifier(.bcp47), [], "transcription failed")
    }
}

@available(macOS 26.0, *)
func segment(from result: SpeechTranscriber.Result) -> Segment? {
    let text = String(result.text.characters).trimmingCharacters(in: .whitespacesAndNewlines)
    if text.isEmpty { return nil }
    var start = result.range.start.seconds
    var end = result.range.end.seconds
    var weighted = 0.0
    var total = 0.0
    for run in result.text.runs {
        if let range = run.audioTimeRange, !start.isFinite || !end.isFinite {
            start = min(start.isFinite ? start : range.start.seconds, range.start.seconds)
            end = max(end.isFinite ? end : range.end.seconds, range.end.seconds)
        }
        if let confidence = run.transcriptionConfidence {
            let weight = Double(result.text[run.range].characters.count)
            weighted += confidence * weight
            total += weight
        }
    }
    return Segment(start: start.isFinite ? start : 0, end: end.isFinite ? end : 0, text: text,
                   confidence: total > 0 ? weighted / total : nil)
}

#endif
func language(of text: String) -> [String: Any] {
    let recognizer = NLLanguageRecognizer()
    recognizer.processString(text)
    let hypotheses = recognizer.languageHypotheses(withMaximum: 5)
    var named: [String: Double] = [:]
    for (key, value) in hypotheses { named[key.rawValue] = value }
    return ["dominant": recognizer.dominantLanguage?.rawValue ?? NSNull(), "hypotheses": named]
}

func transcribeCommand(_ path: String, _ work: String, _ locales: [String]) async -> [String:Any] {
    guard let audio = await exportAudio(path, work) else {
        return ["schema_version": 1, "has_audio": false, "candidates": []]
    }
    defer { try? FileManager.default.removeItem(at: audio) }
    var candidates: [[String: Any]] = []
    #if compiler(>=6.2)
    if #available(macOS 26.0, *) {
    let passes = locales.map { id in Task { await transcribe(audio, id) } }
    for (id, pass) in zip(locales, passes) {
        let (resolved, segments, error) = await pass.value
        let text = segments.map(\.text).joined(separator: " ")
        let confidences = segments.compactMap(\.confidence)
        var rows: [[String: Any]] = []
        for item in segments {
            let row: [String: Any] = ["start": item.start, "end": item.end, "text": item.text,
                                      "confidence": item.confidence ?? NSNull()]
            rows.append(row)
        }
        var candidate: [String: Any] = [:]
        candidate["requested_locale"] = id
        candidate["locale"] = resolved ?? NSNull()
        candidate["error"] = error ?? NSNull()
        candidate["words"] = text.split(whereSeparator: { $0.isWhitespace }).count
        let mean: Any = confidences.isEmpty ? NSNull() : confidences.reduce(0, +) / Double(confidences.count)
        candidate["mean_confidence"] = mean
        candidate["language"] = language(of: text)
        candidate["segments"] = rows
        candidates.append(candidate)
    }
    }
    #endif
    return ["schema_version": 1, "has_audio": true, "candidates": candidates]
}

struct RecognizedLine: Sendable { let text: String; let confidence: Double }

func recognize(_ image: CGImage, _ languages: [String]) -> [RecognizedLine]? {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    request.recognitionLanguages = languages
    let handler = VNImageRequestHandler(cgImage: image, orientation: .up, options: [:])
    do { try handler.perform([request]) } catch { return nil }
    return (request.results ?? []).compactMap { observation in
        guard let candidate = observation.topCandidates(1).first else { return nil }
        return RecognizedLine(text: candidate.string, confidence: Double(candidate.confidence))
    }
}

func page(_ path: String, _ lines: [RecognizedLine]?) -> [String: Any] {
    guard let lines else { return ["path": path, "lines": [], "error": "vision failed"] }
    return ["path": path, "lines": lines.map { ["text": $0.text, "confidence": $0.confidence] as [String: Any] }]
}

func ocrCommand(_ languages: [String], _ paths: [String]) async -> [String:Any] {
    typealias ResultPage = (Int, Bool, [RecognizedLine]?)
    var pages = Array(repeating: [String: Any](), count: paths.count)
    await withTaskGroup(of: ResultPage.self) { group in
        func submit(_ i: Int) {
            group.addTask {
                autoreleasepool {
                    let options: [CFString: Any] = [
                        kCGImageSourceCreateThumbnailFromImageAlways: true,
                        kCGImageSourceCreateThumbnailWithTransform: true,
                        kCGImageSourceThumbnailMaxPixelSize: 2048
                    ]
                    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: paths[i]) as CFURL, nil),
                          let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
                    else { return (i, false, nil) }
                    return (i, true, recognize(image, languages))
                }
            }
        }
        for i in 0..<min(4, paths.count) { submit(i) }
        var next = 4
        for await (i, decoded, lines) in group {
            pages[i] = decoded ? page(paths[i], lines) : ["path": paths[i], "lines": [], "error": "decode failed"]
            if next < paths.count { submit(next); next += 1 }
        }
    }
    return ["schema_version": 1, "pages": pages]
}

func point(_ p: CGPoint) -> [String: Double] {
    ["x": Double(p.x), "y": Double(1 - p.y)]
}

func box(_ r: CGRect) -> [String: Double] {
    ["x": Double(r.minX), "y": Double(1 - r.maxY),
     "width": Double(r.width), "height": Double(r.height)]
}

func readPage(_ path: String) {
let url = URL(fileURLWithPath: path)
guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
      let width = props[kCGImagePropertyPixelWidth] as? Int,
      let height = props[kCGImagePropertyPixelHeight] as? Int,
      width > 0, height > 0, width <= 12000, height <= 12000,
      Int64(width) * Int64(height) <= 60_000_000 else {
    fail("Image cannot be decoded or exceeds the 12000-edge / 60-million-pixel limit")
}
let exifOrientation = (props[kCGImagePropertyOrientation] as? Int) ?? 1
let swapsAxes = (5...8).contains(exifOrientation)
let orientedWidth = swapsAxes ? height : width
let orientedHeight = swapsAxes ? width : height
// ImageIO applies EXIF, including mirrored orientations, before Vision sees pixels.
let options: [CFString: Any] = [
    kCGImageSourceCreateThumbnailFromImageAlways: true,
    kCGImageSourceCreateThumbnailWithTransform: true,
    kCGImageSourceThumbnailMaxPixelSize: 6000,
    kCGImageSourceShouldCacheImmediately: true
]
guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else {
    fail("ImageIO could not decode image pixels")
}
let started = Date()
let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
request.recognitionLanguages = ["en-US"]
let handler = VNImageRequestHandler(cgImage: image, orientation: .up, options: [:])
do { try handler.perform([request]) } catch { fail("Apple Vision OCR failed: \(error.localizedDescription)") }
let lines: [[String: Any]] = (request.results ?? []).compactMap { observation in
    guard let candidate = observation.topCandidates(1).first else { return nil }
    return ["text": candidate.string, "confidence": Double(candidate.confidence),
            "source": "apple-vision", "bounding_box": box(observation.boundingBox)]
}
var document: Any = NSNull()
var warnings: [String] = []
if #available(macOS 12.0, *) {
    let segmentation = VNDetectDocumentSegmentationRequest()
    do {
        try handler.perform([segmentation])
        if let page = segmentation.results?.first {
            document = ["source": "apple-vision-document-segmentation",
                        "confidence": Double(page.confidence),
                        "bounding_box": box(page.boundingBox),
                        "corners": ["top_left": point(page.topLeft), "top_right": point(page.topRight),
                                    "bottom_right": point(page.bottomRight), "bottom_left": point(page.bottomLeft)]]
        }
    } catch { warnings.append("Document boundary detection failed; text OCR is available") }
}
let result: [String: Any] = [
    "schema_version": 1, "source": "apple-vision",
    "confidence_semantics": "Vision recognition scores, not calibrated probabilities of correctness",
    "coordinate_space": "normalized_exif_oriented_image_top_left_x_right_y_down",
    "image": ["width": orientedWidth, "height": orientedHeight,
              "original_exif_orientation": exifOrientation,
              "processed_width": image.width, "processed_height": image.height],
    "recognition": ["level": "accurate", "languages": ["en-US"], "language_correction": false],
    "lines": lines, "document": document, "warnings": warnings,
    "processing_seconds": Date().timeIntervalSince(started)
]
do {
    let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([10]))
} catch { fail("Could not encode OCR result: \(error.localizedDescription)") }
}

func fetchVideo(_ uuid: String, _ out: String, _ quality: String) async {
    let access = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
    guard access == .authorized || access == .limited else { fail("Photos access denied") }
    guard let asset = PHAsset.fetchAssets(withLocalIdentifiers: [uuid + "/L0/001"], options: nil).firstObject,
          asset.mediaType == .video else { fail("Video not found") }
    let options = PHVideoRequestOptions()
    options.isNetworkAccessAllowed = true
    options.deliveryMode = quality == "medium" ? .mediumQualityFormat : .highQualityFormat
    options.version = quality == "medium" ? .current : .original
    let preset = quality == "medium" ? AVAssetExportPresetMediumQuality : AVAssetExportPresetPassthrough
    let session: AVAssetExportSession? = await withCheckedContinuation { continuation in
        PHImageManager.default().requestExportSession(forVideo: asset, options: options, exportPreset: preset) { session, _ in
            continuation.resume(returning: session)
        }
    }
    guard let session else { fail("Export session unavailable") }
    let target = URL(fileURLWithPath: out).appendingPathComponent("video.mov")
    do { try await runExport(session, to: target, as: .mov) } catch { fail("Video export failed") }
    emit(["path": target.path])
}

let args = Array(CommandLine.arguments.dropFirst())
func arg(_ key: String) -> String? {
    guard let i = args.firstIndex(of: key), i + 1 < args.count else { return nil }
    return args[i+1]
}
umask(0o077)
switch args.first {
case "frames" where args.count == 5, "analyze" where args.count == 6:
    guard let interval = Double(args[3]), interval.isFinite, interval > 0,
          let edge = Int(args[4]), edge >= 64 else { fail("Bad sampling options", 2) }
    if args[0] == "frames" { emit(await frames(args[1], args[2], interval, edge)) }
    else {
        let locales = args[5].split(separator: ",").map(String.init)
        async let speech = transcribeCommand(args[1], args[2], locales)
        var output = await frames(args[1], args[2], interval, edge, languages: locales)
        output["candidates"] = await speech["candidates"]
        emit(output)
    }
case "transcribe" where args.count >= 4:
    emit(await transcribeCommand(args[1], args[2], Array(args[3...])))
case "ocr" where args.count >= 3:
    emit(await ocrCommand(args[1].split(separator: ",").map(String.init), Array(args[2...])))
case "read-page" where args.count == 2: readPage(args[1])
case "locales":
    #if compiler(>=6.2)
    if #available(macOS 26.0, *) {
        let supported = await SpeechTranscriber.supportedLocales.map { $0.identifier(.bcp47) }.sorted()
        let installed = await SpeechTranscriber.installedLocales.map { $0.identifier(.bcp47) }.sorted()
        emit(["supported": supported, "installed": installed])
    } else { emit(["supported": [], "installed": []]) }
    #else
    emit(["supported": [], "installed": []])
    #endif
case "fetch-video":
    guard let id = arg("--uuid"), UUID(uuidString: id) != nil, let out = arg("--out"),
          let quality = arg("--quality"), ["medium","original"].contains(quality) else { fail("Invalid fetch request") }
    try FileManager.default.createDirectory(atPath: out, withIntermediateDirectories: true)
    await fetchVideo(id, out, quality)
case "open":
    guard let id = arg("--uuid"), let uuid = UUID(uuidString: id) else { fail("Invalid identifier") }
    var error: NSDictionary?
    let source = "tell application \"Photos\"\nactivate\nspotlight {media item id \"\(uuid.uuidString)/L0/001\"}\nend tell"
    guard let script = NSAppleScript(source: source) else { fail("Invalid Photos script") }
    script.executeAndReturnError(&error)
    guard error == nil else { fail("Photos could not open item") }
    emit(["ok": true])
default: fail("Expected analyze, frames, transcribe, ocr, locales, fetch-video, open or read-page", 2)
}
