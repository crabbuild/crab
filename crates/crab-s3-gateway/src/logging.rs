//! Log policy for every process that serves the gateway.

use tracing::Level;

/// Whether a tracing event may be written by a process serving the gateway.
///
/// `s3s` debug events include complete signed requests and signature
/// material, and its XML decoder attaches raw malformed bodies to error
/// events. A host must apply this to its log output whatever the log level.
#[must_use]
pub fn log_event_is_safe(target: &str, level: &Level) -> bool {
    if target != "s3s" && !target.starts_with("s3s::") {
        return true;
    }
    let raw_body_logger = target == "s3s::http::de" || target.starts_with("s3s::http::de::");
    !raw_body_logger && matches!(*level, Level::ERROR | Level::WARN | Level::INFO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_filter_cannot_expose_signed_requests_or_malformed_bodies() {
        assert!(!log_event_is_safe("s3s::service", &Level::DEBUG));
        assert!(!log_event_is_safe("s3s::ops::signature", &Level::TRACE));
        assert!(!log_event_is_safe("s3s::http::de", &Level::ERROR));
        assert!(log_event_is_safe("s3s::service", &Level::ERROR));
        assert!(log_event_is_safe("crab_s3_gateway::server", &Level::DEBUG));
        assert!(log_event_is_safe("s3store", &Level::DEBUG));
    }
}
