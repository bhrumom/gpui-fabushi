import SwiftUI
import WebKit

#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

// MARK: - SwiftUI WebView Host Container

/// Complete SwiftUI host container for installed `.fapp` Mini-Apps:
/// - Offline `fabushi-app://<app_id>/` rendering via `FabushiAppSchemeHandler`
/// - Bidirectional `fabushi.host.v1` RPC bridge (`webkit.messageHandlers.fabushiHost`)
/// - Human-AI Takeover banner with instant one-tap takeover
/// - Circuit Breaker quarantine recovery banner with one-tap A/B rollback
/// - Native Permission Diff Gate modal sheet on privilege-escalating upgrades
public struct FabushiWebViewHost: View {
    public let appId: String
    public let entryPath: String
    @ObservedObject public var controller: FabushiAppHostController
    public var onClose: (() -> Void)?

    @State private var activeWebView: WKWebView?

    public init(
        appId: String,
        entryPath: String = "ui/web/index.html",
        controller: FabushiAppHostController,
        onClose: (() -> Void)? = nil
    ) {
        self.appId = appId
        self.entryPath = entryPath
        self.controller = controller
        self.onClose = onClose
    }

    public var body: some View {
        VStack(spacing: 0) {
            if let agentName = controller.activeTakeoverAgent {
                FabushiTakeoverBanner(agentName: agentName) {
                    controller.releaseTakeoverToHuman()
                    pushHostEvent(
                        event: "host.takeoverChanged",
                        payload: ["active": false, "owner": "human"]
                    )
                }
            }

            if controller.quarantinedAppIds.contains(appId) {
                FabushiQuarantineBanner(appId: appId) {
                    controller.rollback(appId: appId)
                }
            } else {
                FabushiWKWebViewRepresentable(
                    appId: appId,
                    entryPath: entryPath,
                    controller: controller,
                    onWebViewReady: { wv in
                        self.activeWebView = wv
                    },
                    onClose: onClose
                )
            }

            if let toast = controller.lastToastMessage {
                Text(toast)
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(Color.black.opacity(0.82), in: Capsule())
                    .padding(.bottom, 10)
            }
        }
        .sheet(item: $controller.pendingPermissionDiff) { diff in
            FabushiPermissionDiffSheet(
                report: diff,
                onApprove: { controller.approvePendingUpgrade() },
                onCancel: { controller.cancelPendingUpgrade() }
            )
        }
    }

    public func pushHostEvent(event: String, payload: [String: Any]) {
        guard let webView = activeWebView else { return }
        let envelope: [String: Any] = [
            "protocol": "fabushi.host.v1",
            "event": event,
            "payload": payload,
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: envelope),
              let json = String(data: data, encoding: .utf8)
        else { return }
        webView.callAsyncJavaScript(
            "if (window.__fabushiHostReceive) { window.__fabushiHostReceive(payload); }",
            arguments: ["payload": json],
            in: nil,
            in: .page,
            completionHandler: nil
        )
    }
}

// MARK: - Human-AI Takeover Banner & Quarantine Recovery Banner

public struct FabushiTakeoverBanner: View {
    public let agentName: String
    public let onTakeOver: () -> Void

    public init(agentName: String, onTakeOver: @escaping () -> Void) {
        self.agentName = agentName
        self.onTakeOver = onTakeOver
    }

    public var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "sparkles")
                .foregroundStyle(.yellow)
            Text("AI Agent (\(agentName)) is operating this Mini-App")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
            Spacer()
            Button("Take Over", action: onTakeOver)
                .font(.footnote.weight(.bold))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color.white, in: Capsule())
                .foregroundStyle(Color.indigo)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(Color.indigo)
    }
}

public struct FabushiQuarantineBanner: View {
    public let appId: String
    public let onRollback: () -> Void

    public init(appId: String, onRollback: @escaping () -> Void) {
        self.appId = appId
        self.onRollback = onRollback
    }

    public var body: some View {
        VStack(spacing: 14) {
            Image(systemName: "shield.lefthalf.filled.trianglebadge.exclamationmark")
                .font(.largeTitle)
                .foregroundStyle(.orange)
            Text("Mini-App Quarantined (Circuit Breaker)")
                .font(.headline)
            Text("\(appId) exceeded its crash budget and was safely isolated. You can roll back atomically to the last known-good slot.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
            Button("Rollback to Previous Version", action: onRollback)
                .buttonStyle(.borderedProminent)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding()
    }
}

// MARK: - Permission Diff Gate Sheet

public struct FabushiPermissionDiffSheet: View {
    public let report: FabushiPermissionDiffReport
    public let onApprove: () -> Void
    public let onCancel: () -> Void

    public init(
        report: FabushiPermissionDiffReport,
        onApprove: @escaping () -> Void,
        onCancel: @escaping () -> Void
    ) {
        self.report = report
        self.onApprove = onApprove
        self.onCancel = onCancel
    }

    public var body: some View {
        NavigationStack {
            List {
                Section("Upgrade Summary") {
                    LabeledContent("App ID", value: report.appId)
                    LabeledContent("Version", value: "\(report.fromVersion) → \(report.toVersion)")
                    if let tier = report.trustTierChanged {
                        HStack {
                            Image(systemName: tier.downgraded ? "exclamationmark.triangle.fill" : "checkmark.shield")
                                .foregroundStyle(tier.downgraded ? .red : .green)
                            Text("Trust Tier: \(tier.from) → \(tier.to)")
                                .foregroundStyle(tier.downgraded ? .red : .primary)
                        }
                    }
                }

                if !report.addedRequired.isEmpty {
                    Section("New Required Permissions") {
                        ForEach(report.addedRequired, id: \.self) { cap in
                            Label(cap, systemImage: "lock.shield")
                                .foregroundStyle(.orange)
                        }
                    }
                }

                if !report.addedOptional.isEmpty {
                    Section("New Optional Permissions") {
                        ForEach(report.addedOptional, id: \.self) { cap in
                            Label(cap, systemImage: "key")
                        }
                    }
                }

                if !report.addedHosts.isEmpty {
                    Section("New Network Hosts") {
                        ForEach(report.addedHosts, id: \.self) { host in
                            Label(host, systemImage: "network")
                                .foregroundStyle(.blue)
                        }
                    }
                }
            }
            .navigationTitle("Review Permission Changes")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Approve & Upgrade", action: onApprove)
                        .fontWeight(.semibold)
                }
            }
        }
    }
}

// MARK: - Platform WebView Representable + WKScriptMessageHandler Bridge

#if os(iOS)
private typealias PlatformViewRepresentable = UIViewRepresentable
#else
private typealias PlatformViewRepresentable = NSViewRepresentable
#endif

private struct FabushiWKWebViewRepresentable: PlatformViewRepresentable {
    let appId: String
    let entryPath: String
    let controller: FabushiAppHostController
    let onWebViewReady: (WKWebView) -> Void
    let onClose: (() -> Void)?

    func makeCoordinator() -> Coordinator {
        Coordinator(appId: appId, controller: controller, onClose: onClose)
    }

    #if os(iOS)
    func makeUIView(context: Context) -> WKWebView {
        buildWebView(coordinator: context.coordinator)
    }

    func updateUIView(_ uiView: WKWebView, context: Context) {}
    #else
    func makeNSView(context: Context) -> WKWebView {
        buildWebView(coordinator: context.coordinator)
    }

    func updateNSView(_ nsView: WKWebView, context: Context) {}
    #endif

    private func buildWebView(coordinator: Coordinator) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.defaultWebpagePreferences.allowsContentJavaScript = true

        let schemeHandler = FabushiAppSchemeHandler(expectedAppId: appId, core: controller.core)
        config.setURLSchemeHandler(schemeHandler, forURLScheme: FabushiAppSchemeHandler.scheme)

        let userContent = WKUserContentController()
        userContent.add(coordinator, name: Coordinator.messageHandlerName)

        let bootstrapScript = WKUserScript(
            source: Self.bridgeBootstrapSource,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        userContent.addUserScript(bootstrapScript)
        config.userContentController = userContent

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.navigationDelegate = coordinator
        coordinator.webView = webView

        let cleanEntry = entryPath.hasPrefix("/") ? String(entryPath.dropFirst()) : entryPath
        if let launchUrl = URL(string: "\(FabushiAppSchemeHandler.scheme)://\(appId)/\(cleanEntry)") {
            webView.load(URLRequest(url: launchUrl))
        }

        DispatchQueue.main.async {
            onWebViewReady(webView)
        }
        return webView
    }

    /// Document-start helper that binds `window.__fabushiHostReceive` to emit DOM events
    /// consumable by `@fabushi/app-sdk`'s `FabushiHostClient`.
    private static let bridgeBootstrapSource = """
    (function () {
      if (window.__fabushiBridgeBootstrapped) return;
      window.__fabushiBridgeBootstrapped = true;
      window.__fabushiHostReceive = function (msg) {
        try {
          var parsed = typeof msg === 'string' ? JSON.parse(msg) : msg;
          window.dispatchEvent(new CustomEvent('fabushi:hostMessage', { detail: parsed }));
        } catch (_) {}
      };
    })();
    """

    final class Coordinator: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
        static let messageHandlerName = "fabushiHost"

        let appId: String
        let controller: FabushiAppHostController
        let onClose: (() -> Void)?
        weak var webView: WKWebView?
        private let rpcQueue = DispatchQueue(label: "com.fabushi.apphost.rpc", qos: .userInitiated)

        init(appId: String, controller: FabushiAppHostController, onClose: (() -> Void)?) {
            self.appId = appId
            self.controller = controller
            self.onClose = onClose
        }

        func userContentController(
            _ userContentController: WKUserContentController,
            didReceive message: WKScriptMessage
        ) {
            guard message.name == Self.messageHandlerName else { return }
            // Strict origin & main-frame enforcement
            guard message.frameInfo.isMainFrame,
                  let originUrl = message.frameInfo.request.url,
                  originUrl.scheme?.lowercased() == FabushiAppSchemeHandler.scheme,
                  originUrl.host?.lowercased() == appId.lowercased()
            else {
                return
            }

            let requestJson: String
            if let str = message.body as? String {
                requestJson = str
            } else if JSONSerialization.isValidJSONObject(message.body),
                      let data = try? JSONSerialization.data(withJSONObject: message.body),
                      let encoded = String(data: data, encoding: .utf8) {
                requestJson = encoded
            } else {
                return
            }

            let parsedRequest = requestJson.data(using: .utf8)
                .flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
            let requestMethod = parsedRequest?["method"] as? String
            let requestParams = parsedRequest?["params"] as? [String: Any] ?? [:]

            let core = controller.core
            let targetAppId = appId
            rpcQueue.async { [weak self] in
                let responseJson: String
                do {
                    responseJson = try core.dispatchBridgeRpc(appId: targetAppId, requestJson: requestJson)
                } catch {
                    responseJson = Self.makeErrorJson(id: "", code: -32603, kind: "INTERNAL_ERROR", message: error.localizedDescription)
                }

                // Only trigger native UI side effects AFTER Rust Core authorizes & approves the RPC (`ok == true`).
                let authorizedOk: Bool = {
                    guard let data = responseJson.data(using: .utf8),
                          let resp = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                          let ok = resp["ok"] as? Bool
                    else { return false }
                    return ok
                }()

                DispatchQueue.main.async {
                    guard let self else { return }
                    if authorizedOk, let method = requestMethod {
                        self.handleNativeUiSideEffect(method: method, params: requestParams)
                    }
                    guard let wv = self.webView else { return }
                    wv.callAsyncJavaScript(
                        "if (window.__fabushiHostReceive) { window.__fabushiHostReceive(payload); }",
                        arguments: ["payload": responseJson],
                        in: nil,
                        in: .page,
                        completionHandler: nil
                    )
                }
            }
        }

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let url = navigationAction.request.url else {
                decisionHandler(.cancel)
                return
            }
            // Only permit navigation within this app's verified offline fabushi-app:// origin
            if url.scheme?.lowercased() == FabushiAppSchemeHandler.scheme &&
               url.host?.lowercased() == appId.lowercased() {
                decisionHandler(.allow)
            } else {
                decisionHandler(.cancel)
            }
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            Task { @MainActor in
                controller.recordCrash(appId: appId, reason: "WKWebView WebContent process terminated")
            }
        }

        private func handleNativeUiSideEffect(method: String, params: [String: Any]) {
            switch method {
            case "ui.toast":
                if let msg = params["message"] as? String {
                    Task { @MainActor in
                        controller.lastToastMessage = msg
                    }
                }
            case "ui.close":
                Task { @MainActor in
                    onClose?()
                }
            case "ui.haptics":
                #if os(iOS)
                let style = params["style"] as? String ?? "light"
                Task { @MainActor in
                    switch style {
                    case "heavy":
                        UIImpactFeedbackGenerator(style: .heavy).impactOccurred()
                    case "medium":
                        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                    case "success":
                        UINotificationFeedbackGenerator().notificationOccurred(.success)
                    case "warning":
                        UINotificationFeedbackGenerator().notificationOccurred(.warning)
                    case "error":
                        UINotificationFeedbackGenerator().notificationOccurred(.error)
                    case "selection":
                        UISelectionFeedbackGenerator().selectionChanged()
                    default:
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                    }
                }
                #endif
            default:
                break
            }
        }

        private static func makeErrorJson(id: String, code: Int, kind: String, message: String) -> String {
            let obj: [String: Any] = [
                "protocol": "fabushi.host.v1",
                "id": id,
                "ok": false,
                "error": [
                    "code": code,
                    "kind": kind,
                    "message": message,
                ],
            ]
            if let data = try? JSONSerialization.data(withJSONObject: obj),
               let str = String(data: data, encoding: .utf8) {
                return str
            }
            return #"{"protocol":"fabushi.host.v1","id":"","ok":false,"error":{"code":-32603,"kind":"INTERNAL_ERROR","message":"serialization failed"}}"#
        }
    }
}
