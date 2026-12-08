package com.fabushi.apphost

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

// ---------------------------------------------------------------------------
// Version Timeline & One-Click Revert Sheet
// ---------------------------------------------------------------------------

@Composable
fun FabushiVersionTimelineSheet(
    appName: String,
    headRevId: String?,
    revisions: List<FabushiStudioRevisionSummary>,
    onSelectDiff: (FabushiStudioRevisionSummary) -> Unit,
    onLaunchPreview: (FabushiStudioRevisionSummary) -> Unit,
    onRevert: (FabushiStudioRevisionSummary) -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var pendingRevert by remember { mutableStateOf<FabushiStudioRevisionSummary?>(null) }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "$appName Timeline",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.Bold,
            )
            TextButton(onClick = onDismiss) { Text("Close") }
        }

        if (revisions.isEmpty()) {
            Text(
                text = "No revision checkpoints recorded yet.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        } else {
            revisions.forEach { rev ->
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
                ) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = rev.message.ifBlank { "(no commit message)" },
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.weight(1f),
                            )
                            if (rev.revId == headRevId) {
                                StudioBadge("HEAD", Color(0xFF4338CA))
                            }
                            rev.releaseVersion?.let { ver ->
                                val ch = rev.releaseChannel ?: "release"
                                val badgeColor = if (ch == "stable") Color(0xFF15803D) else Color(0xFFD97706)
                                StudioBadge("$ch v$ver", badgeColor)
                            }
                        }

                        Text(
                            text = "${rev.authorKind.uppercase()} · ${rev.revId.take(12)} · ${rev.fileCount} files",
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            OutlinedButton(onClick = { onSelectDiff(rev) }) { Text("Diff") }
                            OutlinedButton(onClick = { onLaunchPreview(rev) }) { Text("Preview") }
                            if (rev.revId != headRevId) {
                                Spacer(Modifier.weight(1f))
                                TextButton(onClick = { pendingRevert = rev }) {
                                    Text("Revert", color = MaterialTheme.colorScheme.error)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pendingRevert?.let { target ->
        AlertDialog(
            onDismissRequest = { pendingRevert = null },
            title = { Text("Revert to Checkpoint?") },
            text = {
                Text(
                    "Creates a new non-destructive checkpoint restoring all files to \"${target.message}\" (${target.revId.take(10)}).",
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        onRevert(target)
                        pendingRevert = null
                    },
                ) {
                    Text("Revert")
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingRevert = null }) { Text("Cancel") }
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Offline Tree Diff & Permission Escalation Preview Sheet
// ---------------------------------------------------------------------------

@Composable
fun FabushiTreeDiffPreviewSheet(
    report: FabushiUpgradeDiffReport,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
    title: String = "Revision Diff",
    onApplyReleaseNotes: ((String) -> Unit)? = null,
) {
    Column(
        modifier = modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
            TextButton(onClick = onDismiss) { Text("Done") }
        }

        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            StudioBadge("+${report.totalLinesAdded}", Color(0xFF15803D))
            StudioBadge("-${report.totalLinesRemoved}", Color(0xFFB91C1C))
            StudioBadge("${report.files.size} files", Color(0xFF1D4ED8))
        }

        if (report.suggestedReleaseNotes.isNotBlank()) {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Suggested Release Notes", style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
                    Text(report.suggestedReleaseNotes, style = MaterialTheme.typography.bodySmall)
                    if (onApplyReleaseNotes != null) {
                        TextButton(onClick = { onApplyReleaseNotes(report.suggestedReleaseNotes) }) {
                            Text("Use as Release Notes")
                        }
                    }
                }
            }
        }

        report.permissionDiff?.takeIf { it.requiresUserApproval }?.let { perm ->
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = Color(0xFFFFF7ED)),
            ) {
                Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(
                        "Permission Diff Gate Warning",
                        style = MaterialTheme.typography.labelLarge,
                        fontWeight = FontWeight.Bold,
                        color = Color(0xFFC2410C),
                    )
                    perm.addedRequired.forEach { cap -> Text("• Required capability: $cap", style = MaterialTheme.typography.bodySmall) }
                    perm.addedHosts.forEach { host -> Text("• Network host: $host", style = MaterialTheme.typography.bodySmall) }
                }
            }
        }

        HorizontalDivider()

        report.files.forEach { file ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val kindColor = when (file.kind) {
                        FabushiFileChangeKind.ADDED -> Color(0xFF15803D)
                        FabushiFileChangeKind.MODIFIED -> Color(0xFF1D4ED8)
                        FabushiFileChangeKind.REMOVED -> Color(0xFFB91C1C)
                    }
                    StudioBadge(file.kind.name, kindColor)
                    Text(
                        text = file.path,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        modifier = Modifier.weight(1f).padding(horizontal = 8.dp),
                    )
                    Text(
                        text = if (file.isBinary) "binary" else "+${file.linesAdded} -${file.linesRemoved}",
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                    )
                }

                file.unifiedDiff?.takeIf { it.isNotBlank() }?.let { diffText ->
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(Color(0xFFF3F4F6), RoundedCornerShape(8.dp))
                            .horizontalScroll(rememberScrollState())
                            .padding(8.dp),
                    ) {
                        diffText.split('\n').forEach { line ->
                            val color = when {
                                line.startsWith("+") && !line.startsWith("+++") -> Color(0xFF15803D)
                                line.startsWith("-") && !line.startsWith("---") -> Color(0xFFB91C1C)
                                line.startsWith("@@") -> Color(0xFF4338CA)
                                else -> Color(0xFF111827)
                            }
                            Text(
                                text = line.ifEmpty { " " },
                                color = color,
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                            )
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SemVer Auto-Bump & On-Device Stage-1 Preflight Dialog
// ---------------------------------------------------------------------------

@Composable
fun FabushiAutoBumpDialog(
    currentVersion: String,
    manifestJson: String,
    studio: FabushiMiniAppStudioClient,
    onBumped: (FabushiManifestBumpResult) -> Unit,
    onDismiss: () -> Unit,
    initialReleaseNotes: String = "",
    preflightReport: FabushiPreflightReport? = null,
) {
    var selectedBump by remember { mutableStateOf(FabushiSemVerBumpKind.PATCH) }
    var releaseNotes by remember { mutableStateOf(initialReleaseNotes) }
    var errorMessage by remember { mutableStateOf<String?>(null) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Bump Version (v$currentVersion)") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    FabushiSemVerBumpKind.entries.forEach { kind ->
                        FilterChip(
                            selected = selectedBump == kind,
                            onClick = { selectedBump = kind },
                            label = { Text(kind.displayTitle) },
                        )
                    }
                }

                OutlinedTextField(
                    value = releaseNotes,
                    onValueChange = { releaseNotes = it },
                    label = { Text("Release Notes") },
                    minLines = 3,
                    modifier = Modifier.fillMaxWidth(),
                )

                preflightReport?.let { report ->
                    val statusColor = if (report.passed) Color(0xFF15803D) else Color(0xFFB91C1C)
                    Text(
                        text = if (report.passed) "Stage-1 Preflight Passed" else "Preflight Blocked (${report.blockers.size})",
                        color = statusColor,
                        fontWeight = FontWeight.SemiBold,
                        style = MaterialTheme.typography.labelLarge,
                    )
                    if (report.summary.isNotBlank()) {
                        Text(report.summary, style = MaterialTheme.typography.bodySmall)
                    }
                }

                errorMessage?.let { err ->
                    Text(err, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    runCatching {
                        val trimmed = releaseNotes.trim().ifEmpty { null }
                        studio.bumpManifestVersion(manifestJson, selectedBump, trimmed)
                    }.onSuccess { result ->
                        errorMessage = null
                        onBumped(result)
                    }.onFailure { err ->
                        errorMessage = err.message ?: err.toString()
                    }
                },
            ) {
                Text("Apply Bump")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("Cancel") }
        },
    )
}

// ---------------------------------------------------------------------------
// Isolated Preview Launch Container (`preview.<app_id>`)
// ---------------------------------------------------------------------------

@Composable
fun FabushiIsolatedPreviewHost(
    preview: FabushiPreviewInstallResult,
    stateHolder: FabushiAppHostStateHolder,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    onRefresh: (() -> Unit)? = null,
    onDeclarativeAction: ((FabushiDeclarativeUiAction) -> Unit)? = null,
) {
    var declarativeMode by remember(preview.appId) {
        mutableStateOf(!preview.hasWebUi && preview.hasDeclarativeUi)
    }
    var loadedSchema by remember(preview.appId) { mutableStateOf<MiniAppUiSchema?>(null) }
    var schemaError by remember(preview.appId) { mutableStateOf<String?>(null) }

    LaunchedEffect(preview.appId, preview.version, declarativeMode) {
        if (declarativeMode) {
            runCatching { stateHolder.loadDeclarativeUi(preview.appId) }
                .onSuccess {
                    loadedSchema = it
                    schemaError = null
                }
                .onFailure { schemaError = it.message ?: it.toString() }
        }
    }

    val handleClose: () -> Unit = {
        stateHolder.clearActivePreview(purgeData = true)
        onClose()
    }

    Column(modifier = modifier.fillMaxSize()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(Color(0xFFFACC15))
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = "ISOLATED PREVIEW · ${preview.slug} v${preview.version}",
                color = Color(0xFF111827),
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.Bold,
                modifier = Modifier.weight(1f),
            )
            if (preview.hasWebUi && preview.hasDeclarativeUi) {
                TextButton(onClick = { declarativeMode = !declarativeMode }) {
                    Text(if (declarativeMode) "Web UI" else "Native UI", color = Color(0xFF111827))
                }
            }
            if (onRefresh != null) {
                TextButton(onClick = onRefresh) { Text("Refresh", color = Color(0xFF111827)) }
            }
            TextButton(onClick = handleClose) { Text("Close", color = Color(0xFF111827)) }
        }

        Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
            if (declarativeMode) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .padding(12.dp),
                ) {
                    val schema = loadedSchema
                    when {
                        schema != null -> FabushiDeclarativeUi(
                            schema = schema,
                            onAction = { action -> onDeclarativeAction?.invoke(action) },
                        )
                        schemaError != null -> Text(
                            text = schemaError.orEmpty(),
                            color = MaterialTheme.colorScheme.error,
                        )
                        else -> Text("Loading Declarative UI...")
                    }
                }
            } else {
                FabushiWebViewHost(
                    appId = preview.appId,
                    stateHolder = stateHolder,
                    entryPath = preview.entryPath,
                    onClose = handleClose,
                )
            }
        }
    }
}

@Composable
private fun StudioBadge(label: String, color: Color) {
    Surface(
        color = color.copy(alpha = 0.14f),
        shape = RoundedCornerShape(12.dp),
    ) {
        Text(
            text = label,
            color = color,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.Bold,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
        )
    }
}
