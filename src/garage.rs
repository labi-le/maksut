use crate::*;
use aws_sdk_s3::config::{
    BehaviorVersion, Builder as S3ConfigBuilder, Credentials, Region, RequestChecksumCalculation,
    ResponseChecksumValidation, SharedHttpClient,
};
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::Builder as HttpClientBuilder;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;

/// Object uploads to the S3-compatible store. Keys are content addresses, so a
/// retried upload of the same bytes overwrites an identical object.
pub(crate) struct GarageClient {
    /// Configured S3 client.
    client: aws_sdk_s3::Client,
    /// Bucket holding the objects.
    bucket: String,
    /// Largest object accepted on either path.
    max_bytes: u64,
    /// Bound on one upload or download.
    timeout: Duration,
}

/// Failure class of a Garage operation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GarageError {
    /// The upload failed.
    Put,
    /// The download failed.
    Get,
    /// The object exceeds the configured size limit.
    TooLarge,
}

impl GarageClient {
    /// Builds the client from `[garage]` plus the two credential variables.
    /// Missing credentials or an empty endpoint leave the store disabled rather
    /// than half-configured: ingest then never starts.
    pub(crate) fn from_config() -> Option<Self> {
        let settings = &config().garage;
        if settings.endpoint.trim().is_empty() {
            return None;
        }
        let access = non_empty_env("GARAGE_ACCESS_KEY_ID")?;
        let secret = non_empty_env("GARAGE_SECRET_ACCESS_KEY")?;
        Some(Self::with_settings(settings, &access, &secret))
    }

    /// Builds a client from explicit settings and credentials.
    pub(crate) fn with_settings(settings: &GarageSettings, access: &str, secret: &str) -> Self {
        let credentials = Credentials::new(access, secret, None, None, "maksut-env");
        let shared = S3ConfigBuilder::new()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(settings.region.clone()))
            .endpoint_url(settings.endpoint.trim())
            .credentials_provider(credentials)
            .http_client(http_client())
            // Garage serves buckets as path segments, not host names.
            .force_path_style(true)
            // Only the mandatory checksum is computed: every extra algorithm
            // moves the body into a chunked encoding this client does not need.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .build();
        Self {
            client: aws_sdk_s3::Client::from_conf(shared),
            bucket: settings.bucket.clone(),
            max_bytes: settings.max_bytes,
            timeout: Duration::from_secs(settings.timeout_secs),
        }
    }

    /// Uploads `bytes` under `key`.
    ///
    /// # Errors
    ///
    /// Returns `TooLarge` when the body exceeds the limit and `Put` when the request fails.
    pub(crate) async fn put(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), GarageError> {
        let Ok(size) = u64::try_from(bytes.len()) else {
            return Err(GarageError::TooLarge);
        };
        if size > self.max_bytes {
            return Err(GarageError::TooLarge);
        }
        let request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type(content_type)
            .body(ByteStream::from(bytes));
        // The SDK retries on its own; this outer bound keeps a stalled socket
        // from holding an ingest permit forever.
        match time::timeout(self.timeout, request.send()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(GarageError::Put),
        }
    }

    /// Fetches one content-addressed object under `max_bytes` and `timeout`.
    ///
    /// # Errors
    ///
    /// Returns `Get` when the request fails and `TooLarge` when the object exceeds the limit.
    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, GarageError> {
        let request = self.client.get_object().bucket(&self.bucket).key(key);
        let Some(deadline) = time::Instant::now().checked_add(self.timeout) else {
            return Err(GarageError::Get);
        };
        let Ok(Ok(response)) = time::timeout_at(deadline, request.send()).await else {
            return Err(GarageError::Get);
        };
        if response
            .content_length()
            .and_then(|len| u64::try_from(len).ok())
            .is_some_and(|len| len > self.max_bytes)
        {
            return Err(GarageError::TooLarge);
        }
        let mut body = response.body;
        let mut out = Vec::new();
        loop {
            let next = match time::timeout_at(deadline, body.next()).await {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(Some(Err(_))) | Err(_) => return Err(GarageError::Get),
                Ok(None) => break,
            };
            let Ok(out_len) = u64::try_from(out.len()) else {
                return Err(GarageError::TooLarge);
            };
            let Ok(chunk_len) = u64::try_from(next.len()) else {
                return Err(GarageError::TooLarge);
            };
            if out_len.saturating_add(chunk_len) > self.max_bytes {
                return Err(GarageError::TooLarge);
            }
            out.extend_from_slice(&next);
        }
        if out.is_empty() {
            return Err(GarageError::Get);
        }
        Ok(out)
    }
}

/// Builds the HTTP connector shared with the rest of the process.
///
/// `aws-sdk-s3` 1.x otherwise pulls in the end-of-life rustls 0.21 through its
/// built-in connector.
fn http_client() -> SharedHttpClient {
    HttpClientBuilder::new()
        .tls_provider(Provider::Rustls(CryptoMode::Ring))
        .build_https()
}

/// Reads an environment variable, treating blank values as absent.
fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
