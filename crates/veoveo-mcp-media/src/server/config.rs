//! The server's configuration. Every flag has its environment variable. The Hub
//! issues the database login and the access-token trust when Media registers, so neither
//! is configured here. The provider's address has no default: an installation names the
//! provider it calls.
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

use anyhow::{Context, ensure};
use clap::{Parser, ValueEnum};
use secrecy::SecretString;
use url::Url;
use veoveo_hub_sdk::{
    PublicDeployment, durable_tasks::CallbackUrls, parse_allowed_host_authority,
    registration::PublicBase,
};
use veoveo_mcp_artifact::contract::RetentionDays;

use crate::run::{RunCompletion, RunSettings};

#[derive(Parser)]
#[command(name = "veoveo-mcp-media", about = "Media MCP server")]
pub(super) struct Args {
    /// Emit native public metadata only, without provider/Hub/database initialization.
    #[arg(long)]
    pub describe_registration: bool,
    #[arg(long, env = "VEOVEO_DEPLOYMENT_ID")]
    pub deployment_id: veoveo_hub_sdk::DeploymentId,
    #[arg(long, env = "VEOVEO_PORT", default_value_t = 8802)]
    pub port: u16,
    /// The origin where the Hub reaches Media; Media serves MCP at
    /// `{public_base_url}/media/mcp` and registers that URL.
    #[arg(long, env = "VEOVEO_PUBLIC_BASE_URL")]
    pub public_base_url: String,
    /// How a run learns its result. Webhooks require the deployment's HTTPS public
    /// base from the Hub registration. Status checks send no webhook URL.
    #[arg(long, env = "MEDIA_COMPLETION", value_enum, default_value_t = Completion::StatusChecks)]
    completion: Completion,
    /// The Hub's RFC 8414 issuer; registration discovers its endpoint from there.
    #[arg(
        long,
        env = "VEOVEO_HUB_ISSUER",
        required_unless_present = "describe_registration"
    )]
    pub hub_issuer: Option<Url>,
    /// The installation's registration secret or native opaque initial-access reference.
    #[arg(
        long,
        env = "VEOVEO_REGISTRATION_SECRET",
        required_unless_present = "describe_registration",
        hide_env_values = true,
        value_parser = parse_secret
    )]
    pub registration_secret: Option<SecretString>,
    /// Private deployment key and native saved registration retained across process restarts.
    #[arg(
        long,
        env = "VEOVEO_KEY_DIRECTORY",
        default_value = "/var/lib/veoveo/media/keys"
    )]
    pub key_directory: PathBuf,
    /// The generation provider's API origin. No default: tests and the local
    /// installation name the fake provider.
    #[arg(
        long,
        env = "MEDIA_PROVIDER_URL",
        required_unless_present = "describe_registration"
    )]
    pub provider_url: Option<Url>,
    /// The provider's API key.
    #[arg(
        long,
        env = "MEDIA_PROVIDER_API_KEY",
        required_unless_present = "describe_registration",
        hide_env_values = true,
        value_parser = parse_secret
    )]
    pub provider_api_key: Option<SecretString>,
    /// The secret the provider signs its webhooks with.
    #[arg(
        long,
        env = "MEDIA_PROVIDER_WEBHOOK_SECRET",
        required_unless_present = "describe_registration",
        hide_env_values = true,
        value_parser = parse_secret
    )]
    pub provider_webhook_secret: Option<SecretString>,
    /// The hosts outputs may be fetched from, as `host` or `host:port`. Empty admits the
    /// provider's own host only.
    #[arg(
        long = "output-host",
        env = "MEDIA_OUTPUT_HOSTS",
        value_delimiter = ','
    )]
    pub output_hosts: Vec<String>,
    /// The most bytes one output may hold.
    #[arg(long, env = "MEDIA_OUTPUT_MAX_BYTES", default_value_t = 2 * 1024 * 1024 * 1024)]
    pub output_max_bytes: u64,
    /// How long a run waits for the provider's outcome, in seconds.
    #[arg(long, env = "MEDIA_GENERATION_TIMEOUT_SECS", default_value_t = 2 * 60 * 60)]
    pub generation_timeout_secs: u64,
    /// How long a run's Task and its prediction stay readable after it ended, in days.
    #[arg(long, env = "MEDIA_RUN_RETENTION_DAYS", default_value_t = 30)]
    pub run_retention_days: u16,
    /// How long Artifact keeps a run's outputs, in days. Unset keeps them until deleted.
    #[arg(long, env = "MEDIA_OUTPUT_RETENTION_DAYS")]
    pub output_retention_days: Option<u16>,
    #[arg(long, env = "VEOVEO_ALLOW_LOOPBACK_HOSTS", default_value_t = false)]
    pub allow_loopback_hosts: bool,
    #[arg(
        long = "allowed-host",
        env = "VEOVEO_ALLOWED_HOSTS",
        value_name = "HOST",
        value_delimiter = ',',
        value_parser = parse_allowed_host
    )]
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Completion {
    Webhook,
    StatusChecks,
}

impl Args {
    pub fn public_deployment(&self) -> anyhow::Result<PublicDeployment> {
        PublicDeployment::new(&self.public_base_url)
    }

    pub fn callbacks(
        &self,
        public_base: Option<&PublicBase>,
    ) -> anyhow::Result<Option<CallbackUrls>> {
        match self.completion {
            Completion::Webhook => {
                let base =
                    public_base.context("MEDIA_COMPLETION=webhook requires a Hub public base")?;
                ensure!(
                    base.url().scheme() == "https",
                    "MEDIA_COMPLETION=webhook requires an HTTPS Hub public base"
                );
                Ok(Some(CallbackUrls::at_public_base(base, crate::server())))
            }
            Completion::StatusChecks => Ok(None),
        }
    }

    pub fn run_retention(&self) -> Duration {
        Duration::from_secs(u64::from(self.run_retention_days.max(1)) * 24 * 60 * 60)
    }

    /// How runs wait, store outputs and reconcile bills.
    pub fn run_settings(&self) -> anyhow::Result<RunSettings> {
        let output_retention = self
            .output_retention_days
            .map(RetentionDays::new)
            .transpose()
            .map_err(|error| anyhow::anyhow!("MEDIA_OUTPUT_RETENTION_DAYS: {error}"))?;
        Ok(RunSettings {
            completion: match self.completion {
                Completion::Webhook => RunCompletion::Events,
                Completion::StatusChecks => RunCompletion::status_checks(),
            },
            generation_timeout: Duration::from_secs(self.generation_timeout_secs.max(60)),
            output_max_bytes: self.output_max_bytes,
            output_hosts: self
                .output_hosts
                .iter()
                .map(|host| host.trim().to_ascii_lowercase())
                .filter(|host| !host.is_empty())
                .collect::<BTreeSet<_>>(),
            output_retention,
            ..RunSettings::default()
        })
    }
}

fn parse_secret(value: &str) -> Result<SecretString, String> {
    (!value.is_empty())
        .then(|| SecretString::from(value))
        .ok_or_else(|| "secret must not be empty".to_owned())
}

fn parse_allowed_host(value: &str) -> Result<String, String> {
    let value = value.trim();
    parse_allowed_host_authority(value)
        .map(|_| value.to_owned())
        .ok_or_else(|| "expected a host authority such as vv-mcp-media.internal:8802".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Result<Args, clap::Error> {
        let mut argv = vec![
            "veoveo-mcp-media",
            "--deployment-id",
            "019a5b30-0000-7000-8000-000000000001",
            "--public-base-url",
            "http://vv-mcp-media.internal:8802",
            "--hub-issuer",
            "http://vv-hub.internal:8080",
            "--registration-secret",
            "placeholder",
            "--provider-api-key",
            "not-printed-key",
            "--provider-webhook-secret",
            "not-printed-secret",
        ];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv)
    }

    #[test]
    fn the_provider_address_is_required() {
        assert!(args(&[]).is_err());
        let args = args(&["--provider-url", "http://127.0.0.1:8803"]).unwrap();
        assert_eq!(
            args.provider_url.as_ref().unwrap().as_str(),
            "http://127.0.0.1:8803/"
        );
        let settings = args.run_settings().unwrap();
        assert!(settings.output_hosts.is_empty());
        assert_eq!(args.port, 8802);
    }

    #[test]
    fn webhook_completion_uses_the_deployments_public_base() {
        use veoveo_task::{CallbackToken, StepOperationId};

        let checked = args(&["--provider-url", "http://127.0.0.1:8803"]).unwrap();
        let base = PublicBase::parse(
            "https://veoveo.example.com/instances/019a5b30-0000-7000-8000-000000000001/media",
        )
        .unwrap();
        assert!(checked.callbacks(Some(&base)).unwrap().is_none());
        assert_eq!(
            checked.run_settings().unwrap().completion,
            RunCompletion::status_checks()
        );
        let webhooks = args(&[
            "--provider-url",
            "http://127.0.0.1:8803",
            "--completion",
            "webhook",
        ])
        .unwrap();
        assert_eq!(
            veoveo_hub_sdk::public_allowed_hosts(
                &webhooks
                    .public_deployment()
                    .unwrap()
                    .with_public_base(Some(base.clone())),
                false
            ),
            vec!["vv-mcp-media.internal:8802", "veoveo.example.com"]
        );
        assert_eq!(
            webhooks.run_settings().unwrap().completion,
            RunCompletion::Events
        );
        let operation = StepOperationId::new();
        let token = CallbackToken::parse(&"A".repeat(43)).unwrap();
        let callbacks = webhooks.callbacks(Some(&base)).unwrap().unwrap();
        assert_eq!(
            callbacks.operation(operation, &token).as_str(),
            format!("{base}/operations/{operation}/{}", token.expose())
        );
        assert!(webhooks.callbacks(None).is_err());
        let insecure = PublicBase::parse("http://127.0.0.1:8080/instances/test/media").unwrap();
        assert!(webhooks.callbacks(Some(&insecure)).is_err());
    }

    #[test]
    fn output_hosts_are_normalized() {
        let args = args(&[
            "--provider-url",
            "http://127.0.0.1:8803",
            "--output-host",
            "CDN.Example, other.example:8443",
        ])
        .unwrap();
        let settings = args.run_settings().unwrap();
        assert_eq!(
            settings.output_hosts,
            BTreeSet::from(["cdn.example".to_owned(), "other.example:8443".to_owned()])
        );
    }
    #[test]
    fn offline_description_needs_no_provider_or_registration_credentials() {
        let args = Args::try_parse_from([
            "veoveo-mcp-media",
            "--describe-registration",
            "--deployment-id",
            "019a5b30-0000-7000-8000-000000000001",
            "--public-base-url",
            "https://media.example",
        ])
        .unwrap();
        assert!(args.describe_registration);
        assert!(args.hub_issuer.is_none());
        assert!(args.registration_secret.is_none());
        assert!(args.provider_url.is_none());
        assert!(args.provider_api_key.is_none());
        assert!(args.provider_webhook_secret.is_none());
    }
}
