import SwiftUI

struct LicensesView: View {
    private static let files = ["overview", "rust", "apache-2.0"]

    private let paragraphs = files.flatMap { name -> [String] in
        guard let file = Bundle.main.url(forResource: name, withExtension: "txt"), let text = try? String(contentsOf: file, encoding: .utf8)
        else { return [] }
        return text.components(separatedBy: "\n\n").map { $0.trimmingCharacters(in: .newlines) }.filter { !$0.isEmpty }
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 8) {
                ForEach(paragraphs.indices, id: \.self) { Text(paragraphs[$0]).font(.footnote) }
            }
            .padding()
        }
        .navigationTitle("开源许可")
        .navigationBarTitleDisplayMode(.inline)
    }
}
