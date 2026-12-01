#![cfg(windows)]

use lrc_directory::{DirectoryClient, DirectoryError, DEFAULT_ENDPOINT};

/// Opt-in verification of the release endpoint through the same Windows TLS client
/// used by the panel. The service disallows empty passwords when provisioning accounts.
#[test]
#[ignore = "contacts the configured release directory over HTTPS"]
fn deployed_winhttp_reports_invalid_credentials() {
    let result = DirectoryClient::default().login(
        "lrc-deployment-connectivity-probe",
        "",
        "lrc-connectivity-probe-0001",
        "LRC HTTPS verification",
    );
    match result {
        Err(DirectoryError::Unauthorized) => {}
        Err(error) => panic!("Windows HTTPS verification at {DEFAULT_ENDPOINT} returned {error}"),
        Ok(_) => panic!("The directory accepted an invalid login"),
    }
}
