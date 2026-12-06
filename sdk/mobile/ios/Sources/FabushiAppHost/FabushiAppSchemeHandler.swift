import Foundation
import WebKit

/// `WKURLSchemeHandler` serving verified offline `fabushi-app://<app_id>/<rel_path>` assets
/// directly from Rust Core (`FabushiMobileAppCore::resolve_asset`) with strict CSP & MIME headers.
///
/// Security invariants:
/// - Pins requests to `expectedAppId` so one Mini-App WebView can never read another app's assets.
/// - Rejects path traversal (`..`, `\`, NUL, percent-encoded dot segments) before invoking Rust Core.
/// - Sets `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `Cross-Origin-Resource-Policy: same-origin`,
///   and `X-Fabushi-Asset-Sha256` on every response.
public final class FabushiAppSchemeHandler: NSObject, WKURLSchemeHandler {
    public static let scheme = "fabushi-app"
    public static let defaultOfflineCsp =
        "default-src 'self' fabushi-app:; script-src 'self' fabushi-app: 'wasm-unsafe-eval'; " +
        "style-src 'self' fabushi-app: 'unsafe-inline'; img-src 'self' fabushi-app: data: blob:; " +
        "connect-src 'none'; object-src 'none'; frame-ancestors 'none'; base-uri 'none';"

    private let expectedAppId: String
    private let core: any FabushiMobileAppCoreProtocol
    private let workQueue = DispatchQueue(label: "com.fabushi.apphost.scheme", qos: .userInitiated)
    private let lock = NSLock()
    private var activeTasks: Set<ObjectIdentifier> = []

    public init(expectedAppId: String, core: any FabushiMobileAppCoreProtocol) {
        self.expectedAppId = expectedAppId.lowercased()
        self.core = core
        super.init()
    }

    public func webView(_ webView: WKWebView, start urlSchemeTask: any WKURLSchemeTask) {
        let taskId = ObjectIdentifier(urlSchemeTask)
        lock.lock()
        activeTasks.insert(taskId)
        lock.unlock()

        guard let url = urlSchemeTask.request.url else {
            finishWithError(urlSchemeTask, taskId: taskId, code: NSURLErrorBadURL, reason: "Missing URL")
            return
        }

        guard let parsed = Self.validateAndExtractAssetPath(url: url, expectedAppId: expectedAppId) else {
            finishWithStatus(urlSchemeTask, taskId: taskId, url: url, statusCode: 403, body: "Forbidden asset path")
            return
        }

        workQueue.async { [weak self] in
            guard let self else { return }
            guard self.isTaskActive(taskId) else { return }

            do {
                let payload = try self.core.resolveAsset(appId: parsed.appId, relPath: parsed.relPath)
                let csp = payload.cspHeader.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    ? Self.defaultOfflineCsp
                    : payload.cspHeader

                let headers: [String: String] = [
                    "Content-Type": payload.mimeType,
                    "Content-Length": String(payload.bytes.count),
                    "Content-Security-Policy": csp,
                    "X-Content-Type-Options": "nosniff",
                    "Cross-Origin-Resource-Policy": "same-origin",
                    "Cache-Control": "no-store",
                    "X-Fabushi-Asset-Sha256": payload.sha256,
                ]

                guard let response = HTTPURLResponse(
                    url: url,
                    statusCode: 200,
                    httpVersion: "HTTP/1.1",
                    headerFields: headers
                ) else {
                    self.finishWithError(
                        urlSchemeTask,
                        taskId: taskId,
                        code: NSURLErrorCannotParseResponse,
                        reason: "Failed to construct HTTPURLResponse"
                    )
                    return
                }

                DispatchQueue.main.async {
                    guard self.consumeTask(taskId) else { return }
                    urlSchemeTask.didReceive(response)
                    urlSchemeTask.didReceive(payload.bytes)
                    urlSchemeTask.didFinish()
                }
            } catch FabushiAppCoreError.appNotFound {
                self.finishWithStatus(urlSchemeTask, taskId: taskId, url: url, statusCode: 404, body: "Asset not found")
            } catch FabushiAppCoreError.appQuarantined(let msg) {
                self.finishWithStatus(urlSchemeTask, taskId: taskId, url: url, statusCode: 423, body: msg)
            } catch {
                self.finishWithStatus(
                    urlSchemeTask,
                    taskId: taskId,
                    url: url,
                    statusCode: 403,
                    body: "Asset verification failed: \(error.localizedDescription)"
                )
            }
        }
    }

    public func webView(_ webView: WKWebView, stop urlSchemeTask: any WKURLSchemeTask) {
        let taskId = ObjectIdentifier(urlSchemeTask)
        lock.lock()
        activeTasks.remove(taskId)
        lock.unlock()
    }

    /// Validates `fabushi-app://<app_id>/<rel_path>` and enforces strict host pinning + traversal checks.
    public static func validateAndExtractAssetPath(
        url: URL,
        expectedAppId: String
    ) -> (appId: String, relPath: String)? {
        guard url.scheme?.lowercased() == Self.scheme else { return nil }
        guard let host = url.host?.lowercased(), host == expectedAppId.lowercased() else { return nil }

        // Reject percent-encoded traversal or backslashes in raw path
        let rawPath = url.path
        if rawPath.contains("\\") || rawPath.contains("\0") {
            return nil
        }

        let trimmed = rawPath.hasPrefix("/") ? String(rawPath.dropFirst()) : rawPath
        let relPath = trimmed.isEmpty ? "ui/web/index.html" : trimmed

        let segments = relPath.split(separator: "/", omittingEmptySubsequences: false)
        for seg in segments {
            if seg.isEmpty || seg == "." || seg == ".." {
                return nil
            }
        }

        return (appId: host, relPath: relPath)
    }

    private func isTaskActive(_ taskId: ObjectIdentifier) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return activeTasks.contains(taskId)
    }

    private func consumeTask(_ taskId: ObjectIdentifier) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return activeTasks.remove(taskId) != nil
    }

    private func finishWithStatus(
        _ task: any WKURLSchemeTask,
        taskId: ObjectIdentifier,
        url: URL,
        statusCode: Int,
        body: String
    ) {
        let data = Data(body.utf8)
        let headers: [String: String] = [
            "Content-Type": "text/plain; charset=utf-8",
            "Content-Length": String(data.count),
            "Content-Security-Policy": "default-src 'none';",
            "X-Content-Type-Options": "nosniff",
            "Cache-Control": "no-store",
        ]
        let response = HTTPURLResponse(
            url: url,
            statusCode: statusCode,
            httpVersion: "HTTP/1.1",
            headerFields: headers
        )
        DispatchQueue.main.async {
            guard self.consumeTask(taskId) else { return }
            if let response {
                task.didReceive(response)
                task.didReceive(data)
                task.didFinish()
            } else {
                task.didFailWithError(URLError(.cannotLoadFromNetwork))
            }
        }
    }

    private func finishWithError(
        _ task: any WKURLSchemeTask,
        taskId: ObjectIdentifier,
        code: Int,
        reason: String
    ) {
        let err = NSError(
            domain: "com.fabushi.apphost.scheme",
            code: code,
            userInfo: [NSLocalizedDescriptionKey: reason]
        )
        DispatchQueue.main.async {
            guard self.consumeTask(taskId) else { return }
            task.didFailWithError(err)
        }
    }
}
