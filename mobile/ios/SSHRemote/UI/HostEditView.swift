import SwiftUI

struct HostEditView: View {
    private let app: AppModel
    private let isNew: Bool
    @StateObject private var form: HostForm
    @State private var confirming: Confirmation?
    @State private var sharing = false

    private enum Confirmation { case replaceKey, forgetFingerprint }

    init(_ app: AppModel, _ id: String?) {
        self.app = app
        isNew = id == nil
        _form = StateObject(wrappedValue: HostForm(
            initial: id.flatMap(app.hosts.find), hosts: app.hosts,
            hasPassword: id.map { app.secrets.has($0, .password) } ?? false,
            generateKey: { try? generateEd25519(comment: "sshr \(AppModel.deviceName)") },
            saveSecret: app.secrets.save))
    }

    var body: some View {
        Form {
            addressSection
            Section {
                Picker("登录方式", selection: $form.auth) {
                    Text("用密钥登录").tag(AuthKind.key)
                    Text("用密码登录").tag(AuthKind.password)
                }
                .pickerStyle(.segmented)
                if form.auth == .password {
                    SecureField(isNew ? "密码" : "密码（不填就用已保存的）", text: $form.password)
                }
            }
            if form.auth == .key { keySection }
            if let fingerprint = form.fingerprint { fingerprintSection(fingerprint) }
            if form.saveFailed { Banner("没能把密钥或密码存进钥匙串，请重试。", isError: true) }
        }
        .navigationTitle(isNew ? "添加电脑" : "修改电脑")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            Button("保存") { if form.save() { app.show(.hosts) } }.disabled(form.problem != nil)
        }
        .sheet(isPresented: $sharing) { ShareSheet(text: form.publicKey) }
        .modifier(Confirmations(confirming: $confirming, form: form))
    }

    private var addressSection: some View {
        Section {
            TextField("名称（可不填）", text: $form.name)
            TextField("地址", text: $form.address).keyboardType(.URL)
            TextField("端口", text: $form.port).keyboardType(.numberPad)
            TextField("用户名", text: $form.user).keyboardType(.asciiCapable)
        } footer: {
            if let problem = form.problem { Text(problem) }
        }
        .autocorrectionDisabled()
        .textInputAutocapitalization(.never)
    }

    /// Copying and sharing save the host first: the user goes to another app
    /// with the key then, and this one may be ended meanwhile.
    private var keySection: some View {
        Section {
            Text(form.publicKey).font(.footnote.monospaced()).textSelection(.enabled)
            Button("保存并复制") { if form.save() { UIPasteboard.general.string = form.publicKey } }.disabled(form.problem != nil)
            Button("保存并分享") { if form.save() { sharing = true } }.disabled(form.problem != nil)
            Button("重新生成") { confirming = .replaceKey }
        } header: {
            Text("公钥")
        } footer: {
            Text("把这行公钥加到电脑的 ~/.ssh/authorized_keys 文件里（每个公钥占一行）。私钥只保存在这台手机上。")
        }
    }

    private func fingerprintSection(_ fingerprint: String) -> some View {
        Section("已确认的主机指纹") {
            Text(fingerprint).font(.footnote.monospaced()).textSelection(.enabled)
            Button("清除指纹") { confirming = .forgetFingerprint }
        }
    }

    private struct Confirmations: ViewModifier {
        @Binding var confirming: Confirmation?
        let form: HostForm

        func body(content: Content) -> some View {
            content
                .alert("重新生成密钥？", isPresented: shown(.replaceKey)) {
                    Button("重新生成", role: .destructive, action: form.replaceKey)
                    Button("取消", role: .cancel) {}
                } message: {
                    Text("保存后原来的密钥不能再用，要把新的公钥加到电脑上。")
                }
                .alert("清除主机指纹？", isPresented: shown(.forgetFingerprint)) {
                    Button("清除", role: .destructive, action: form.forgetFingerprint)
                    Button("取消", role: .cancel) {}
                } message: {
                    Text("只在电脑重装过系统、主机密钥确实换了时才需要。下次连接会重新让你确认指纹。")
                }
        }

        private func shown(_ which: Confirmation) -> Binding<Bool> {
            Binding(get: { confirming == which }, set: { if !$0 { confirming = nil } })
        }
    }
}
