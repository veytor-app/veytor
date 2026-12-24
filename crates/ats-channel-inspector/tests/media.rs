//! The adapter's media download against the inspector (spec §9 S2 criterion 6): the access token
//! reaches only an allowed `https` host, and a redirect is not followed.

use ats_channel_inspector::{
    CERTIFICATE_PEM, Inspector, MediaRequest, VOICE_NOTE, WhatsappAccount,
};
use ats_core::ids::ChannelAccountId;
use ats_core::messaging::adapters::whatsapp_cloud::{GraphSettings, WhatsappCloud};
use ats_core::messaging::{ChannelAccount, ChannelKind, MediaError, MediaRef, MessagingChannel};
use ats_core::secret::Secret;

async fn setup() -> (Inspector, WhatsappCloud, ChannelAccount) {
    let inspector = Inspector::start(vec![WhatsappAccount::new(
        "1001",
        "2002",
        "token",
        "app-secret",
    )])
    .await
    .unwrap();
    let graph = inspector.graph_url();
    let settings = GraphSettings::from_lookup(&|name| match name {
        "WHATSAPP_GRAPH_BASE_URL" => Some(graph.clone()),
        "WHATSAPP_MEDIA_HOSTS" => Some("127.0.0.1".to_owned()),
        _ => None,
    })
    .unwrap();
    let adapter = WhatsappCloud::direct(settings, Some(CERTIFICATE_PEM.as_bytes())).unwrap();
    let account = ChannelAccount {
        id: ChannelAccountId::new(),
        kind: ChannelKind::Whatsapp,
        sender_id: "1001".to_owned(),
        provider_account_id: "2002".to_owned(),
        access_secret: Secret::new("token".to_owned()),
        webhook_secret: None,
    };
    (inspector, adapter, account)
}

fn media(id: &str) -> MediaRef {
    MediaRef(Secret::new(id.to_owned()))
}

#[tokio::test]
async fn an_allowed_https_host_serves_the_voice_note() {
    let (inspector, adapter, account) = setup().await;
    inspector.set_media_url("m1", &format!("{}/media/m1", inspector.media_url()));
    let audio = adapter.fetch_media(&account, &media("m1")).await.unwrap();
    assert_eq!(audio.bytes, VOICE_NOTE);
    assert_eq!(audio.media_type, "audio/ogg");
}

#[tokio::test]
async fn an_http_url_and_an_unlisted_host_are_never_called() {
    let (inspector, adapter, account) = setup().await;
    let unlisted = inspector.media_url().replace("127.0.0.1", "localhost");
    for url in [
        format!("{}/media/m1", inspector.url()),
        format!("{unlisted}/media/m1"),
    ] {
        inspector.set_media_url("m1", &url);
        assert_eq!(
            adapter.fetch_media(&account, &media("m1")).await,
            Err(MediaError::Permanent { code: "media_url" }),
        );
    }
    assert_eq!(inspector.media_requests(), []);
}

#[tokio::test]
async fn a_redirect_is_refused_and_its_target_never_gets_the_token() {
    let (inspector, adapter, account) = setup().await;
    inspector.set_media_url("m1", &format!("{}/redirect/m1", inspector.media_url()));
    assert_eq!(
        adapter.fetch_media(&account, &media("m1")).await,
        Err(MediaError::Permanent {
            code: "media_refused"
        }),
    );
    assert_eq!(
        inspector.media_requests(),
        [MediaRequest {
            path: "/redirect/m1".to_owned(),
            authorized: true
        }],
    );
}
