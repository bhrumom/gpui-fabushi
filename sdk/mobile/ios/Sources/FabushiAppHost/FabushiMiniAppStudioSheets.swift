import SwiftUI

// MARK: - Version Timeline & One-Click Revert Sheet

/// Displays MiniApp revision checkpoints (`user` / `bot` / `github`), release channel badges,
/// and one-click actions to inspect Diff, launch Isolated Preview, or Revert non-destructively.
public struct FabushiVersionTimelineSheet: View {
    public let appName: String
    public let headRevId: String?
    public let revisions: [FabushiStudioRevisionSummary]
    public let onSelectDiff: (FabushiStudioRevisionSummary) -> Void
    public let onLaunchPreview: (FabushiStudioRevisionSummary) -> Void
    public let onRevert: (FabushiStudioRevisionSummary) -> Void
    public var onDismiss: (() -> Void)?

    @State private var pendingRevertTarget: FabushiStudioRevisionSummary?

    public init(
        appName: String,
        headRevId: String?,
        revisions: [FabushiStudioRevisionSummary],
        onSelectDiff: @escaping (FabushiStudioRevisionSummary) -> Void,
        onLaunchPreview: @escaping (FabushiStudioRevisionSummary) -> Void,
        onRevert: @escaping (FabushiStudioRevisionSummary) -> Void,
        onDismiss: (() -> Void)? = nil
    ) {
        self.appName = appName
        self.headRevId = headRevId
        self.revisions = revisions
        self.onSelectDiff = onSelectDiff
        self.onLaunchPreview = onLaunchPreview
        self.onRevert = onRevert
        self.onDismiss = onDismiss
    }

    public var body: some View {
        NavigationStack {
            List {
                if revisions.isEmpty {
                    Text("No revision checkpoints recorded yet.")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(revisions) { rev in
                        VStack(alignment: .leading, spacing: 8) {
                            HStack(spacing: 6) {
                                Text(rev.message.isEmpty ? "(no commit message)" : rev.message)
                                    .font(.subheadline.weight(.semibold))
                                    .lineLimit(2)
                                Spacer()
                                if rev.revId == headRevId {
                                    badge("HEAD", color: .indigo)
                                }
                                if let ver = rev.releaseVersion {
                                    let ch = rev.releaseChannel ?? "release"
                                    badge("\(ch) v\(ver)", color: ch == "stable" ? .green : .orange)
                                }
                            }

                            HStack(spacing: 10) {
                                Label(rev.authorKind.uppercased(), systemImage: authorIcon(rev.authorKind))
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(.secondary)
                                Text(String(rev.revId.prefix(12)))
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                Text("\(rev.fileCount) files")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                Spacer()
                                if !rev.createdAt.isEmpty {
                                    Text(rev.createdAt)
                                        .font(.caption2)
                                        .foregroundStyle(.tertiary)
                                        .lineLimit(1)
                                }
                            }

                            HStack(spacing: 10) {
                                Button {
                                    onSelectDiff(rev)
                                } label: {
                                    Label("Diff", systemImage: "doc.text.magnifyingglass")
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)

                                Button {
                                    onLaunchPreview(rev)
                                } label: {
                                    Label("Preview", systemImage: "play.circle")
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)

                                if rev.revId != headRevId {
                                    Spacer()
                                    Button(role: .destructive) {
                                        pendingRevertTarget = rev
                                    } label: {
                                        Label("Revert", systemImage: "arrow.uturn.backward")
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                }
                            }
                        }
                        .padding(.vertical, 4)
                    }
                }
            }
            .navigationTitle("\(appName) Timeline")
            .toolbar {
                if let onDismiss {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Close", action: onDismiss)
                    }
                }
            }
            .confirmationDialog(
                "Revert to Checkpoint?",
                isPresented: Binding(
                    get: { pendingRevertTarget != nil },
                    set: { if !$0 { pendingRevertTarget = nil } }
                ),
                presenting: pendingRevertTarget
            ) { target in
                Button("Revert to \(String(target.revId.prefix(10)))", role: .destructive) {
                    onRevert(target)
                    pendingRevertTarget = nil
                }
                Button("Cancel", role: .cancel) {
                    pendingRevertTarget = nil
                }
            } message: { target in
                Text("Creates a new non-destructive checkpoint restoring all files to \"\(target.message)\".")
            }
        }
    }

    private func authorIcon(_ kind: String) -> String {
        switch kind.lowercased() {
        case "bot": return "sparkles"
        case "github": return "chevron.left.forwardslash.chevron.right"
        case "system": return "gearshape"
        default: return "person.fill"
        }
    }

    private func badge(_ text: String, color: Color) -> some View {
        Text(text)
            .font(.caption2.weight(.bold))
            .padding(.horizontal, 7)
            .padding(.vertical, 3)
            .background(color.opacity(0.16), in: Capsule())
            .foregroundStyle(color)
    }
}

// MARK: - Offline Tree Diff & Permission Escalation Preview Sheet

/// Renders a `FabushiUpgradeDiffReport` with file stats, Permission Diff warnings,
/// color-coded unified hunks, and auto-drafted release notes.
public struct FabushiTreeDiffPreviewSheet: View {
    public let title: String
    public let report: FabushiUpgradeDiffReport
    public var onApplyReleaseNotes: ((String) -> Void)?
    public var onDismiss: (() -> Void)?

    public init(
        title: String = "Revision Diff",
        report: FabushiUpgradeDiffReport,
        onApplyReleaseNotes: ((String) -> Void)? = nil,
        onDismiss: (() -> Void)? = nil
    ) {
        self.title = title
        self.report = report
        self.onApplyReleaseNotes = onApplyReleaseNotes
        self.onDismiss = onDismiss
    }

    public var body: some View {
        NavigationStack {
            List {
                Section("Summary") {
                    HStack(spacing: 12) {
                        Label("+\(report.totalLinesAdded)", systemImage: "plus.circle.fill")
                            .foregroundStyle(.green)
                            .font(.subheadline.bold().monospacedDigit())
                        Label("-\(report.totalLinesRemoved)", systemImage: "minus.circle.fill")
                            .foregroundStyle(.red)
                            .font(.subheadline.bold().monospacedDigit())
                        Spacer()
                        Text("\(report.files.count) changed")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }

                    if !report.suggestedReleaseNotes.isEmpty {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("Suggested Release Notes")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.secondary)
                            Text(report.suggestedReleaseNotes)
                                .font(.footnote)
                            if let onApplyReleaseNotes {
                                Button("Use as Release Notes") {
                                    onApplyReleaseNotes(report.suggestedReleaseNotes)
                                }
                                .font(.caption.weight(.semibold))
                            }
                        }
                    }
                }

                if let perm = report.permissionDiff, perm.requiresUserApproval {
                    Section("Permission Diff Gate Warning") {
                        Label("Upgrade adds privileges requiring user approval", systemImage: "exclamationmark.shield.fill")
                            .foregroundStyle(.orange)
                            .font(.subheadline.weight(.semibold))
                        ForEach(perm.addedRequired, id: \.self) { cap in
                            Label("Required: \(cap)", systemImage: "lock.shield")
                                .font(.caption)
                                .foregroundStyle(.orange)
                        }
                        ForEach(perm.addedHosts, id: \.self) { host in
                            Label("Host: \(host)", systemImage: "network")
                                .font(.caption)
                                .foregroundStyle(.blue)
                        }
                    }
                }

                Section("Changed Files (\(report.files.count))") {
                    if report.files.isEmpty {
                        Text("No file differences detected.")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(report.files) { file in
                            VStack(alignment: .leading, spacing: 6) {
                                HStack {
                                    Text(file.kind.rawValue.uppercased())
                                        .font(.caption2.bold())
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(kindColor(file.kind).opacity(0.16), in: Capsule())
                                        .foregroundStyle(kindColor(file.kind))
                                    Text(file.path)
                                        .font(.caption.monospaced())
                                        .lineLimit(1)
                                    Spacer()
                                    if file.isBinary {
                                        Text("binary")
                                            .font(.caption2)
                                            .foregroundStyle(.secondary)
                                    } else {
                                        Text("+\(file.linesAdded) -\(file.linesRemoved)")
                                            .font(.caption2.monospacedDigit())
                                            .foregroundStyle(.secondary)
                                    }
                                }

                                if let unified = file.unifiedDiff, !unified.isEmpty {
                                    ScrollView(.horizontal, showsIndicators: true) {
                                        VStack(alignment: .leading, spacing: 1) {
                                            ForEach(Array(unified.split(separator: "\n", omittingEmptySubsequences: false).enumerated()), id: \.offset) { _, line in
                                                let s = String(line)
                                                Text(s.isEmpty ? " " : s)
                                                    .font(.system(.caption2, design: .monospaced))
                                                    .foregroundStyle(diffLineColor(s))
                                            }
                                        }
                                        .padding(8)
                                    }
                                    .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                                }
                            }
                            .padding(.vertical, 4)
                        }
                    }
                }
            }
            .navigationTitle(title)
            .toolbar {
                if let onDismiss {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Done", action: onDismiss)
                    }
                }
            }
        }
    }

    private func kindColor(_ kind: FabushiFileChangeKind) -> Color {
        switch kind {
        case .added: return .green
        case .modified: return .blue
        case .removed: return .red
        }
    }

    private func diffLineColor(_ line: String) -> Color {
        if line.hasPrefix("+") && !line.hasPrefix("+++") { return .green }
        if line.hasPrefix("-") && !line.hasPrefix("---") { return .red }
        if line.hasPrefix("@@") { return .indigo }
        return .primary
    }
}

// MARK: - SemVer Auto-Bump & On-Device Preflight Sheet

/// Lets mobile authors select `Patch` / `Minor` / `Major` SemVer bump, edit `listing.releaseNotes`,
/// inspect Stage-1 preflight status, and invoke Rust Core `bump_manifest_version_json`.
public struct FabushiAutoBumpSheet: View {
    public let currentVersion: String
    public let manifestJson: String
    public let studio: FabushiMiniAppStudioClient
    public let preflightReport: FabushiPreflightReport?
    public let onBumped: (FabushiManifestBumpResult) -> Void
    public var onDismiss: (() -> Void)?

    @State private var selectedBump: FabushiSemVerBumpKind = .patch
    @State private var releaseNotes: String
    @State private var errorMessage: String?

    public init(
        currentVersion: String,
        manifestJson: String,
        initialReleaseNotes: String = "",
        studio: FabushiMiniAppStudioClient,
        preflightReport: FabushiPreflightReport? = nil,
        onBumped: @escaping (FabushiManifestBumpResult) -> Void,
        onDismiss: (() -> Void)? = nil
    ) {
        self.currentVersion = currentVersion
        self.manifestJson = manifestJson
        self.studio = studio
        self.preflightReport = preflightReport
        self.onBumped = onBumped
        self.onDismiss = onDismiss
        _releaseNotes = State(initialValue: initialReleaseNotes)
    }

    public var body: some View {
        NavigationStack {
            Form {
                Section("Version Increment") {
                    LabeledContent("Current Version", value: "v\(currentVersion)")
                    Picker("Bump Level", selection: $selectedBump) {
                        ForEach(FabushiSemVerBumpKind.allCases) { kind in
                            Text(kind.displayTitle).tag(kind)
                        }
                    }
                    .pickerStyle(.segmented)
                }

                Section("Release Notes (`listing.releaseNotes`)") {
                    TextEditor(text: $releaseNotes)
                        .frame(minHeight: 96)
                }

                if let report = preflightReport {
                    Section("On-Device Stage-1 Preflight") {
                        Label(
                            report.passed ? "Preflight Passed" : "Preflight Blocked (\(report.blockers.count))",
                            systemImage: report.passed ? "checkmark.shield.fill" : "xmark.shield.fill"
                        )
                        .foregroundStyle(report.passed ? .green : .red)
                        Text(report.summary)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                if let errorMessage {
                    Section {
                        Text(errorMessage)
                            .font(.footnote)
                            .foregroundStyle(.red)
                    }
                }
            }
            .navigationTitle("Bump Version")
            .toolbar {
                if let onDismiss {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel", action: onDismiss)
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Apply Bump") {
                        do {
                            let notes = releaseNotes.trimmingCharacters(in: .whitespacesAndNewlines)
                            let res = try studio.bumpManifestVersion(
                                manifestJson: manifestJson,
                                bumpKind: selectedBump,
                                releaseNotes: notes.isEmpty ? nil : notes
                            )
                            errorMessage = nil
                            onBumped(res)
                        } catch {
                            errorMessage = error.localizedDescription
                        }
                    }
                    .fontWeight(.semibold)
                }
            }
        }
    }
}

// MARK: - Isolated Preview Launch Sheet (`preview.<app_id>`)

/// Launches a `localDev` draft MiniApp inside the isolated `preview.<app_id>` namespace with a
/// clear `PREVIEW` banner and automatic Web / Declarative UI switching — zero impact on prod installs.
public struct FabushiIsolatedPreviewSheet: View {
    public let preview: FabushiPreviewInstallResult
    @ObservedObject public var controller: FabushiAppHostController
    public var onRefresh: (() -> Void)?
    public var onDeclarativeAction: ((FabushiDeclarativeUiAction) -> Void)?
    public var onClose: (() -> Void)?

    @State private var showDeclarativeMode: Bool
    @State private var loadedSchema: MiniAppUiSchema?
    @State private var schemaError: String?

    public init(
        preview: FabushiPreviewInstallResult,
        controller: FabushiAppHostController,
        onRefresh: (() -> Void)? = nil,
        onDeclarativeAction: ((FabushiDeclarativeUiAction) -> Void)? = nil,
        onClose: (() -> Void)? = nil
    ) {
        self.preview = preview
        self.controller = controller
        self.onRefresh = onRefresh
        self.onDeclarativeAction = onDeclarativeAction
        self.onClose = onClose
        _showDeclarativeMode = State(initialValue: !preview.hasWebUi && preview.hasDeclarativeUi)
    }

    public var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Image(systemName: "hammer.fill")
                        .foregroundStyle(.black)
                    Text("ISOLATED PREVIEW · \(preview.slug) v\(preview.version)")
                        .font(.caption.weight(.bold))
                        .foregroundStyle(.black)
                        .lineLimit(1)
                    Spacer()
                    if preview.hasWebUi && preview.hasDeclarativeUi {
                        Button(showDeclarativeMode ? "Web UI" : "Native UI") {
                            showDeclarativeMode.toggle()
                            if showDeclarativeMode {
                                loadSchemaIfNeeded()
                            }
                        }
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(Color.black.opacity(0.14), in: Capsule())
                        .foregroundStyle(.black)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color.yellow)

                if showDeclarativeMode {
                    ScrollView {
                        if let schema = loadedSchema {
                            FabushiDeclarativeUiView(schema: schema) { action in
                                onDeclarativeAction?(action)
                            }
                            .padding()
                        } else if let schemaError {
                            Text(schemaError)
                                .font(.footnote)
                                .foregroundStyle(.red)
                                .padding()
                        } else {
                            ProgressView("Loading Declarative UI...")
                                .padding()
                        }
                    }
                    .onAppear(perform: loadSchemaIfNeeded)
                } else {
                    FabushiWebViewHost(
                        appId: preview.appId,
                        entryPath: preview.entryPath,
                        controller: controller,
                        onClose: handleClose
                    )
                }
            }
            .navigationTitle("MiniApp Preview")
            .toolbar {
                if let onRefresh {
                    ToolbarItem(placement: .automatic) {
                        Button {
                            onRefresh()
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                    }
                }
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close", action: handleClose)
                }
            }
        }
    }

    private func loadSchemaIfNeeded() {
        do {
            loadedSchema = try controller.loadDeclarativeUi(appId: preview.appId)
            schemaError = nil
        } catch {
            schemaError = error.localizedDescription
        }
    }

    private func handleClose() {
        controller.clearActivePreview(purgeData: true)
        onClose?()
    }
}
