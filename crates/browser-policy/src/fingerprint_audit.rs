//! Cross-field anti-detect consistency auditor and SSRF-hardened account proxy validator.
//!
//! Enforces 15+ real-world browser fingerprint invariants (Chromium major/TLS alignment,
//! OS vs UA vs `navigator.platform` vs Client Hints vs WebGL vs Font pack coherence, OSR
//! monitor/chrome geometry realism, hardware spec clamping, deterministic seed validity,
//! locale/timezone/geolocation & exit-IP alignment, WebRTC proxy-leak safety, and SSRF-safe
//! remote-DNS fail-closed proxy policy).

use serde::{Deserialize, Serialize};

use crate::fingerprint::FingerprintProfileSpec;
use crate::fingerprint_audit_env::{
    audit_hardware, audit_locale_and_geo, audit_media_devices, audit_noise_seed_and_modes,
    audit_proxy_and_webrtc, audit_screen,
};
use crate::fingerprint_audit_identity::{
    audit_chromium_and_ua, audit_fonts, audit_os_coherence, audit_webgl,
};

pub use crate::fingerprint_proxy::{ProxyValidationError, validate_account_proxy_spec};

/// Severity level of an individual fingerprint audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Overall fingerprint quality grade computed from score and finding severities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditGrade {
    Excellent,
    Good,
    Warning,
    Critical,
}

/// Single structured finding produced by [`audit_fingerprint_profile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintAuditFinding {
    pub code: String,
    pub severity: AuditSeverity,
    pub field: String,
    pub message: String,
    pub remediation: String,
}

/// Optional live proxy exit-IP geographic hint used to verify timezone, locale, and coordinate
/// coherence against the profile's actual egress network location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitGeoHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
}

/// Aggregated cross-field consistency audit report for a [`FingerprintProfileSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintAuditReport {
    pub score: u8,
    pub grade: AuditGrade,
    pub findings: Vec<FingerprintAuditFinding>,
}

impl FingerprintAuditReport {
    /// Whether the profile produced zero findings.
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// Whether the profile has any `Error` or `Critical` finding that should block launch.
    pub fn has_blocking_issues(&self) -> bool {
        self.findings
            .iter()
            .any(|f| matches!(f.severity, AuditSeverity::Error | AuditSeverity::Critical))
    }

    /// Returns all findings at or above `min_severity`.
    pub fn findings_at_least(&self, min_severity: AuditSeverity) -> Vec<&FingerprintAuditFinding> {
        self.findings
            .iter()
            .filter(|f| f.severity >= min_severity)
            .collect()
    }
}

/// Audits a [`FingerprintProfileSpec`] against 15+ cross-field anti-detect, security, and
/// optional live exit-IP geo invariants.
pub fn audit_fingerprint_profile(
    spec: &FingerprintProfileSpec,
    runtime_chromium_major: u32,
    exit_ip_geo: Option<&ExitGeoHint>,
) -> FingerprintAuditReport {
    let mut findings = Vec::new();

    audit_chromium_and_ua(spec, runtime_chromium_major, &mut findings);
    audit_os_coherence(spec, &mut findings);
    audit_webgl(spec, &mut findings);
    audit_screen(spec, &mut findings);
    audit_hardware(spec, &mut findings);
    audit_noise_seed_and_modes(spec, &mut findings);
    audit_media_devices(spec, &mut findings);
    audit_locale_and_geo(spec, exit_ip_geo, &mut findings);
    audit_proxy_and_webrtc(spec, &mut findings);
    audit_fonts(spec, &mut findings);

    let mut score: u8 = 100;
    let mut has_critical = false;
    let mut has_error = false;
    for f in &findings {
        match f.severity {
            AuditSeverity::Critical => {
                has_critical = true;
                score = score.saturating_sub(30);
            }
            AuditSeverity::Error => {
                has_error = true;
                score = score.saturating_sub(18);
            }
            AuditSeverity::Warning => {
                score = score.saturating_sub(8);
            }
            AuditSeverity::Info => {}
        }
    }

    let grade = if has_critical || score < 50 {
        AuditGrade::Critical
    } else if score >= 90 && !has_error {
        AuditGrade::Excellent
    } else if score >= 75 {
        AuditGrade::Good
    } else {
        AuditGrade::Warning
    };

    FingerprintAuditReport {
        score,
        grade,
        findings,
    }
}

pub(crate) fn push_finding(
    findings: &mut Vec<FingerprintAuditFinding>,
    code: &str,
    severity: AuditSeverity,
    field: &str,
    message: impl Into<String>,
    remediation: impl Into<String>,
) {
    findings.push(FingerprintAuditFinding {
        code: code.to_owned(),
        severity,
        field: field.to_owned(),
        message: message.into(),
        remediation: remediation.into(),
    });
}
