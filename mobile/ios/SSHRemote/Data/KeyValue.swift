import Foundation
import os

let log = Logger(subsystem: "com.sshr.ios", category: "sshr")

/// Small persistent texts; a `nil` value removes one.
protocol KeyValue: AnyObject {
    func get(_ key: String) -> String?
    func set(_ key: String, _ value: String?)
    var keys: [String] { get }
}

/// Keeps the texts in a file of the app that is not part of backups.
final class FileKeyValue: KeyValue {
    private let file: URL
    private var values: [String: String]

    init(name: String, directory: URL = .applicationSupportDirectory) {
        file = directory.appending(path: "\(name).json")
        values = [:]
        do {
            values = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: file))
        } catch CocoaError.fileReadNoSuchFile {
            // Nothing was stored yet.
        } catch {
            log.error("cannot read \(self.file.lastPathComponent, privacy: .public): \(error.localizedDescription, privacy: .public)")
            keepUnreadable()
        }
    }

    /// The next change writes a new file.
    private func keepUnreadable() {
        let copy = file.appendingPathExtension("unreadable")
        try? FileManager.default.removeItem(at: copy)
        try? FileManager.default.copyItem(at: file, to: copy)
    }

    func get(_ key: String) -> String? { values[key] }

    var keys: [String] { Array(values.keys) }

    func set(_ key: String, _ value: String?) {
        guard values[key] != value else { return }
        values[key] = value
        do {
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(values).write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            // Replacing the file loses the mark, so it is set every time.
            var mark = URLResourceValues()
            mark.isExcludedFromBackup = true
            var url = file
            try url.setResourceValues(mark)
        } catch {
            log.error("cannot write \(self.file.lastPathComponent, privacy: .public): \(error.localizedDescription, privacy: .public)")
        }
    }
}
