import SwiftUI

@main
struct SSHRemoteApp: App {
    @StateObject private var app = AppModel(
        hosts: FileKeyValue(name: "hosts"), settings: FileKeyValue(name: "settings"),
        drafts: FileKeyValue(name: "drafts"), secrets: Secrets())

    var body: some Scene {
        WindowGroup {
            RootView().environmentObject(app).environmentObject(app.hosts)
        }
    }
}
