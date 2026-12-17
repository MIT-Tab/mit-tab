pub mod admin;
pub mod content;

use std::{env, sync::LazyLock};

use aws_sigv4::http_request::SignableBody;
use axum::http::{HeaderMap, header};
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::{
    auth::login,
    integrations::aws_http::{self, AwsHttp},
    registration::form::valid_email,
};

#[derive(Clone, Serialize)]
pub struct Email {
    pub to_address: String,
    pub subject: String,
    pub text_body: String,
    pub html_body: Option<String>,
    pub reply_to: Option<Vec<String>>,
    pub from_address: Option<String>,
}

impl Email {
    pub fn templated(
        to_address: String,
        subject: String,
        text_body: String,
        template: &str,
        preheader: &str,
        fields: minijinja::Value,
    ) -> Result<Self, sqlx::Error> {
        let html = crate::render::legacy_html::render_fragment(
            template,
            minijinja::context! {
                subject => &subject, preheader, sender_name => "MIT-TAB", ..fields,
            },
        )
        .map_err(|error| sqlx::Error::Decode(error.into()))?;
        Ok(Self {
            to_address,
            subject,
            text_body,
            html_body: Some(html.trim().to_owned()),
            reply_to: None,
            from_address: None,
        })
    }

    pub fn snapshot(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

pub struct Mailer {
    aws: AwsHttp,
    endpoint: Url,
    configuration_set: Option<String>,
    address_list: Option<String>,
    address_list_ready: OnceCell<()>,
    from: String,
    reply_to: Option<String>,
}

fn env_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

fn ses_credentials(
    get: impl Fn(&str) -> Option<String>,
) -> Option<(String, String, Option<String>)> {
    // Hosted tournaments put their Spaces credentials in the generic AWS
    // variables. Never sign SES requests with a storage provider's keys or
    // combine half of one credential pair with half of another.
    let custom_storage = get("BACKUP_STORAGE").is_some_and(|value| value.trim() == "S3")
        && get("BACKUP_S3_ENDPOINT").is_some();
    match (
        get("AWS_SES_ACCESS_KEY_ID"),
        get("AWS_SES_SECRET_ACCESS_KEY"),
    ) {
        (Some(key), Some(secret)) => {
            let mut token = get("AWS_SES_SESSION_TOKEN");
            if token.is_none()
                && !custom_storage
                && get("AWS_ACCESS_KEY_ID").is_none_or(|id| id == key)
            {
                token = get("AWS_SESSION_TOKEN");
            }
            Some((key, secret, token))
        }
        (None, None) if !custom_storage => Some((
            get("AWS_ACCESS_KEY_ID")?,
            get("AWS_SECRET_ACCESS_KEY")?,
            get("AWS_SESSION_TOKEN"),
        )),
        _ => None,
    }
}

static SERVICE: LazyLock<Option<Mailer>> = LazyLock::new(Mailer::from_env);

pub fn service() -> Option<&'static Mailer> {
    SERVICE.as_ref()
}

impl Mailer {
    fn from_env() -> Option<Self> {
        let region = env::var("AWS_SES_REGION").unwrap_or_else(|_| "us-east-1".into());
        if !region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return None;
        }
        let (key, secret, token) = ses_credentials(env_value)?;
        let aws = AwsHttp::new(key, secret, token, region.clone(), "ses")?;
        let endpoint = env_value("MITTAB_SES_ENDPOINT")
            .unwrap_or_else(|| format!("https://email.{region}.amazonaws.com"));
        let endpoint = aws_http::https_endpoint(&endpoint)?;
        let address =
            env_value("EMAIL_FROM_ADDRESS").unwrap_or_else(|| "no-reply@example.com".into());
        if !valid_email(&address) {
            return None;
        }
        let name = env_value("EMAIL_FROM_NAME").unwrap_or_else(|| "MIT-TAB".into());
        let name = name.replace(['\r', '\n', '<', '>'], "");
        let from = format!("{name} <{address}>");
        let reply_to = env::var("EMAIL_REPLY_TO").unwrap_or(address);
        Some(Self {
            aws,
            endpoint,
            from,
            reply_to: valid_email(&reply_to).then_some(reply_to),
            configuration_set: env_value("AWS_SES_CONFIGURATION_SET"),
            address_list: env_value("AWS_MAILMANAGER_ADDRESS_LIST"),
            address_list_ready: OnceCell::new(),
        })
    }

    fn url(&self, segments: &[&str]) -> Result<Url, &'static str> {
        let mut url = self.endpoint.clone();
        url.path_segments_mut()
            .map_err(|_| "Invalid email service endpoint.")?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    async fn request(
        &self,
        method: Method,
        segments: &[&str],
        payload: Option<Value>,
    ) -> Result<StatusCode, &'static str> {
        let url = self.url(segments)?;
        let body = payload.map_or_else(String::new, |payload| payload.to_string());
        let headers = if body.is_empty() {
            &[][..]
        } else {
            &[("content-type", "application/json")][..]
        };
        self.aws
            .request(method, url, headers, SignableBody::Bytes(body.as_bytes()))?
            .body(body)
            .send()
            .await
            .map(|response| response.status())
            .map_err(|_| "The email delivery service could not be reached.")
    }

    async fn ensure_address_list(&self, name: &str) -> Result<(), &'static str> {
        self.address_list_ready
            .get_or_try_init(|| async {
                let root = ["v2", "email", "contact-lists"];
                let status = self
                    .request(Method::GET, &[root[0], root[1], root[2], name], None)
                    .await?;
                if status.is_success() {
                    return Ok(());
                }
                if status == StatusCode::NOT_FOUND {
                    let created = self
                        .request(Method::POST, &root, Some(json!({"ContactListName": name})))
                        .await?;
                    if created.is_success() || created == StatusCode::CONFLICT {
                        return Ok(());
                    }
                }
                Err("The email contact list could not be prepared.")
            })
            .await
            .map(|_| ())
    }

    pub async fn send(&self, email: &Email) -> Result<(), &'static str> {
        if !valid_email(&email.to_address) {
            return Err("Invalid email recipient.");
        }
        let mut body = json!({"Text": {"Data": email.text_body, "Charset": "UTF-8"}});
        if let Some(html) = &email.html_body {
            body["Html"] = json!({"Data": html, "Charset": "UTF-8"});
        }
        let replies = email
            .reply_to
            .clone()
            .unwrap_or_else(|| self.reply_to.iter().cloned().collect());
        let mut payload = json!({
            "FromEmailAddress": email.from_address.as_deref().unwrap_or(&self.from),
            "Destination": {"ToAddresses": [email.to_address]},
            "ReplyToAddresses": replies,
            "Content": {"Simple": {"Subject": {"Data": email.subject, "Charset": "UTF-8"}, "Body": body}},
        });
        if let Some(name) = &self.configuration_set {
            payload["ConfigurationSetName"] = json!(name);
        }
        if let Some(name) = &self.address_list {
            self.ensure_address_list(name).await?;
            payload["ListManagementOptions"] = json!({"ContactListName": name});
        }
        let status = self
            .request(
                Method::POST,
                &["v2", "email", "outbound-emails"],
                Some(payload),
            )
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err("The email delivery service rejected the message.")
        }
    }
}

pub fn origin(headers: &HeaderMap) -> Option<String> {
    if let Some(origin) = env_value("MITTAB_PUBLIC_URL") {
        let url = aws_http::https_endpoint(&origin)?;
        if url.path() != "/" {
            return None;
        }
        return Some(url.origin().ascii_serialization());
    }
    let scheme = if login::secure_request(headers) {
        "https"
    } else {
        "http"
    };
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let authority = host.parse::<axum::http::uri::Authority>().ok()?;
    if authority.as_str().contains('@') {
        return None;
    }
    if !allowed_email_host(authority.host()) {
        return None;
    }
    let url = aws_http::https_endpoint(&format!("{scheme}://{authority}"))?;
    Some(url.origin().ascii_serialization())
}

fn allowed_email_host(host: &str) -> bool {
    let Some(configured) = env_value("MITTAB_ALLOWED_HOSTS").or_else(|| env_value("ALLOWED_HOSTS"))
    else {
        return true;
    };
    host_matches_allowlist(host, &configured)
}

fn host_matches_allowlist(host: &str, allowlist: &str) -> bool {
    let normalized = host.trim_matches(['[', ']']).to_ascii_lowercase();
    allowlist
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|pattern| {
            if pattern == "*" {
                return true;
            }
            let pattern = pattern.to_ascii_lowercase();
            if let Some(suffix) = pattern.strip_prefix('.') {
                normalized == suffix
                    || normalized
                        .strip_suffix(suffix)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            } else {
                normalized == pattern
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{host_matches_allowlist, ses_credentials};

    #[test]
    fn email_never_uses_spaces_credentials_or_mixed_pairs() {
        let mut env = std::collections::HashMap::from([
            ("AWS_ACCESS_KEY_ID", "storage"),
            ("AWS_SECRET_ACCESS_KEY", "storage-secret"),
            ("AWS_SESSION_TOKEN", "storage-token"),
        ]);
        let read = |vars: &std::collections::HashMap<&str, &str>| {
            ses_credentials(|key| vars.get(key).map(|value| (*value).to_owned()))
        };
        assert_eq!(read(&env).unwrap().2.as_deref(), Some("storage-token"));
        env.insert("AWS_SES_ACCESS_KEY_ID", "mail");
        assert!(read(&env).is_none());
        env.remove("AWS_SES_ACCESS_KEY_ID");
        env.insert("BACKUP_STORAGE", "S3");
        env.insert("BACKUP_S3_ENDPOINT", "https://nyc3.digitaloceanspaces.com");
        assert!(read(&env).is_none());
        env.insert("AWS_SES_SECRET_ACCESS_KEY", "mail-secret");
        assert!(read(&env).is_none());
        env.insert("AWS_SES_ACCESS_KEY_ID", "mail");
        assert_eq!(
            read(&env),
            Some(("mail".into(), "mail-secret".into(), None))
        );
        env.insert("AWS_SES_SESSION_TOKEN", "mail-token");
        assert_eq!(read(&env).unwrap().2.as_deref(), Some("mail-token"));
    }

    #[test]
    fn allowed_hosts_matches_exact_subdomain_and_rejects_untrusted_hosts() {
        let list = "tab.example.org, .mit-tab.org";
        assert!(host_matches_allowlist("tab.example.org", list));
        assert!(host_matches_allowlist("TAB.EXAMPLE.ORG", list));
        assert!(host_matches_allowlist("harvard.mit-tab.org", list));
        assert!(host_matches_allowlist("mit-tab.org", list));
        assert!(!host_matches_allowlist("evil-mit-tab.org", list));
        assert!(!host_matches_allowlist("attacker.invalid", list));
    }
}
