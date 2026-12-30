//! One opt-in, fixed-destination delivery adapter. The in-memory inbox is test-only.
use super::{Delivery, valid_email};
use crate::policy_guard::AllowedOrigin;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

const CONFIG_ERROR: &str =
    "Email needs an allowed HTTPS origin, a sender address and a private Resend key file.";
const DESTINATION: &str = "https://api.resend.com/emails";

#[derive(Serialize)]
pub(super) struct Message {
    pub(super) to: [String; 1],
    pub(super) subject: &'static str,
    pub(super) text: String,
}

pub(in crate::accounts) struct Mailer {
    pub(super) origin: String,
    delivery: Transport,
}

enum Transport {
    Resend(Resend),
    #[cfg(test)]
    Inbox(tokio::sync::mpsc::UnboundedSender<Message>),
}

struct Resend {
    client: reqwest::Client,
    authorization: HeaderValue,
    from: String,
}

impl Resend {
    fn request(&self, message: Message) -> reqwest::RequestBuilder {
        self.client.post(DESTINATION)
            .header(AUTHORIZATION, self.authorization.clone())
            .json(&serde_json::json!({
                "from": self.from, "to": message.to, "subject": message.subject, "text": message.text,
            }))
    }

    // The provider body may contain private account information. Discard it.
    fn status(status: reqwest::StatusCode) -> Delivery {
        if status.is_success() {
            Delivery::Accepted
        } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            Delivery::Limited
        } else {
            Delivery::Failed
        }
    }
}

impl Mailer {
    pub(in crate::accounts) fn from_env(
        site: Option<&AllowedOrigin>,
    ) -> Result<Option<Self>, &'static str> {
        let key = std::env::var_os("TERMINALQ_RESEND_KEY_FILE");
        let sender = std::env::var_os("TERMINALQ_MAIL_FROM");
        match (key, sender) {
            (None, None) => Ok(None),
            (Some(path), Some(address)) => Self::resend(
                site.ok_or(CONFIG_ERROR)?,
                Path::new(&path),
                address.to_str().ok_or(CONFIG_ERROR)?,
            )
            .map(Some),
            _ => Err(CONFIG_ERROR),
        }
    }

    fn resend(site: &AllowedOrigin, path: &Path, address: &str) -> Result<Self, &'static str> {
        if !valid_email(address) {
            return Err(CONFIG_ERROR);
        }
        let header = crate::router_access::read_private_key(path).map_err(|_| CONFIG_ERROR)?;
        let mut authorization = HeaderValue::from_str(&header).map_err(|_| CONFIG_ERROR)?;
        authorization.set_sensitive(true);
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| CONFIG_ERROR)?;
        Ok(Self {
            origin: site.origin().to_owned(),
            delivery: Transport::Resend(Resend {
                client,
                authorization,
                from: address.to_owned(),
            }),
        })
    }

    #[cfg(test)]
    pub(super) fn inbox(origin: String) -> (Self, tokio::sync::mpsc::UnboundedReceiver<Message>) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                origin,
                delivery: Transport::Inbox(sender),
            },
            receiver,
        )
    }

    pub(super) async fn send(&self, message: Message) -> Delivery {
        match &self.delivery {
            Transport::Resend(service) => service
                .request(message)
                .send()
                .await
                .map_or(Delivery::Failed, |response| {
                    Resend::status(response.status())
                }),
            #[cfg(test)]
            Transport::Inbox(sender) => {
                if sender.send(message).is_ok() {
                    Delivery::Accepted
                } else {
                    Delivery::Failed
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_single_recipient_request_offline_with_a_private_header() {
        use std::io::Write;
        let site = AllowedOrigin::parse("https://workspace.example.test").unwrap();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let value = crate::auth::random_token(32).unwrap();
        writeln!(file, "{value}").unwrap();
        let sender = "accounts@example.test";
        assert!(Mailer::resend(&site, file.path(), "Two <accounts@example.test>").is_err());
        let mailer = Mailer::resend(&site, file.path(), sender).unwrap();
        let Transport::Resend(service) = mailer.delivery else {
            panic!("Expected Resend request builder");
        };
        let request = service
            .request(Message {
                to: ["member@example.test".into()],
                subject: "Room invitation",
                text: "Open your workspace.".into(),
            })
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), "https://api.resend.com/emails");
        let header = &request.headers()[AUTHORIZATION];
        assert!(header.is_sensitive() && header == format!("Bearer {value}").as_str());
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(
            body == serde_json::json!({"from":sender,"to":["member@example.test"],
            "subject":"Room invitation","text":"Open your workspace."})
        );
    }

    #[test]
    fn distinguishes_provider_limits_from_acceptance_and_failures() {
        use reqwest::StatusCode;
        assert!(Resend::status(StatusCode::OK) == Delivery::Accepted);
        assert!(Resend::status(StatusCode::TOO_MANY_REQUESTS) == Delivery::Limited);
        for status in [
            StatusCode::FOUND,
            StatusCode::BAD_REQUEST,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert!(Resend::status(status) == Delivery::Failed);
        }
    }
}
