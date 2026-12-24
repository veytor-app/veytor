//! Offer sending, sharing and candidate offer page contracts (offers spec §§7.6, 7.7, 7.8 and
//! 7.16), published for clients before the handlers ship. No operation here is served.
//!
//! `OfferDelivery`, `OfferLinkDelivery` and `OfferCodeRequestOutcome` are published as components
//! only: the offer response gains its members with the handlers that fill them.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use ats_core::offers::OfferStatus;

use crate::error::ProblemDetails;
use crate::routes::offers::Offer;

macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident,)* })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }
    )*};
}

names! {
    /// How the current link version reached the candidate.
    OfferLinkDelivery { Email, NoEmail, Phone, Shared, }
    /// The kinds of email the candidate gets.
    OfferDeliveryKind {
        OfferSent,
        OfferAcceptedReceipt,
        OnboardingInvitation,
        OnboardingReuploadRequested,
        OnboardingCompleted,
        OnboardingDocumentAlert,
    }
    OfferDeliveryStatus { Pending, Sending, Sent, Skipped, Failed, }
    OfferDeliverySkipReason {
        NoEmail,
        CandidateErased,
        LinkSuperseded,
        OfferWithdrawn,
        RecipientInactive,
        RecipientChanged,
        SharedRecord,
        RecipientNoAccess,
    }
    /// What the last code request of a phone-bound offer did. Staff only.
    OfferCodeRequestOutcome { Sent, Throttled, Capped, ChannelUnavailable, Ineligible, }
    /// The contact a share issues the entry credential for.
    OfferDispatchContact { Phone, }
    OfferDeclineReason {
        Compensation,
        AcceptedOtherOffer,
        RoleOrScope,
        LocationOrRemote,
        StartDate,
        Personal,
        Other,
    }
}

/// One email of the candidate about an offer.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferDelivery {
    pub kind: OfferDeliveryKind,
    pub status: OfferDeliveryStatus,
    #[schema(required = true)]
    pub skip_reason: Option<OfferDeliverySkipReason>,
    #[schema(format = DateTime)]
    pub at: String,
}

/// The body of a send and of a resend.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendOfferRequest {
    /// The answer window from now. The offer's own when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 1, maximum = 30)]
    pub expires_in_days: Option<u8>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareOfferRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 1, maximum = 30)]
    pub expires_in_days: Option<u8>,
    /// Absent for the plain share, which works for every candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<OfferDispatchContact>,
}

/// The only response that shows a link to a staff user. It is never stored.
#[derive(Serialize, ToSchema)]
pub struct SharedOffer {
    pub offer: Offer,
    pub url: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferStateLetter {
    pub text: String,
    /// The digest of the canonical offer snapshot: the letter and every displayed term.
    pub sha256: String,
}

/// The terms frozen at submission.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferStateTerms {
    pub contract_type_label: String,
    #[schema(format = Date)]
    pub start_date: String,
    pub currency: String,
    pub base_salary_cents: i64,
    pub salary_period: String,
    #[schema(required = true)]
    pub sign_on_bonus_cents: Option<i64>,
    #[schema(required = true)]
    pub variable_pay_target_cents: Option<i64>,
    pub additional_terms: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferStateDisclosure {
    pub text: String,
    pub version: u32,
    pub locale: String,
    pub sha256: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferStateAnswer {
    /// `accepted` or `declined`.
    pub status: OfferStatus,
    #[schema(format = DateTime)]
    pub answered_at: String,
    #[schema(required = true)]
    pub signature_name: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferStateNotice {
    pub privacy_portal_url: String,
}

/// What the candidate's offer page reads.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferState {
    pub organization_name: String,
    pub business_unit_name: String,
    pub job_title: String,
    /// The language of the letter.
    pub language: String,
    /// `sent_to_candidate`, `accepted`, or `declined`.
    pub status: OfferStatus,
    pub letter: OfferStateLetter,
    pub terms: OfferStateTerms,
    #[schema(format = DateTime)]
    pub expires_at: String,
    pub expired: bool,
    pub disclosure: OfferStateDisclosure,
    #[schema(required = true)]
    pub answer: Option<OfferStateAnswer>,
    pub notice: OfferStateNotice,
    /// False when no receipt will be emailed: a shared link, or a candidate without an email.
    pub notified_by_email: bool,
}

/// An offer past its expiry discloses no offer content.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpiredOfferState {
    pub organization_name: String,
    pub language: String,
    /// Always true.
    pub expired: bool,
    #[schema(format = DateTime)]
    pub expires_at: String,
    pub notice: OfferStateNotice,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(untagged)]
pub enum CurrentOffer {
    Open(Box<OfferState>),
    Expired(ExpiredOfferState),
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptOfferRequest {
    #[schema(min_length = 2, max_length = 200)]
    pub signature_name: String,
    pub letter_sha256: String,
    pub disclosure_version: u32,
    pub disclosure_sha256: String,
    /// Must be `true`.
    pub agree_to_electronic_signature: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeclineOfferRequest {
    pub reason: OfferDeclineReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(max_length = 1000)]
    pub note: Option<String>,
}

/// What the page shows before the code of a phone-bound offer is verified. Nothing of the offer.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferProofPrompt {
    pub organization_name: String,
    pub language: String,
    pub notice: OfferStateNotice,
}

/// An acknowledgement only: the handle redeems nothing.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferProofRequested {
    pub handle: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyOfferProof {
    pub code: String,
}

/// Sent back as `Offer-Proof` on every later request.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct OfferProofGrant {
    pub proof_grant: String,
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/send", tag = "offers",
    operation_id = "sendOffer",
    description = "Offer sending contract preview. Requires offers.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = SendOfferRequest,
    responses(
        (status = 200, description = "The offer, in sent_to_candidate.", body = Offer),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden or recipient-change-needs-user.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-state-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn send_offer() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend", tag = "offers",
    operation_id = "resendOffer",
    description = "Offer sending contract preview. Requires offers.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = SendOfferRequest,
    responses(
        (status = 200, description = "Success. Every older link has stopped.", body = Offer),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden or recipient-change-needs-user.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn resend_offer() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/share", tag = "offers",
    operation_id = "shareOffer",
    description = "Offer sending contract preview. Requires offers.manage and a signed-in user: an API key is refused.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = ShareOfferRequest,
    responses(
        (status = 200, description = "The link, shown once.", body = SharedOffer, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-state-conflict or offer-contact-unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn share_offer() {}

#[utoipa::path(
    get, path = "/v1/offers/current", tag = "offers", operation_id = "getCurrentOffer",
    description = "Candidate offer page contract preview. Public, with the link's token. A phone-bound offer also needs the proof grant.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    responses(
        (status = 200, description = "The offer, or its expired state.", body = CurrentOffer),
        (status = 400, description = "Invalid-token: one body for every refusal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_current_offer() {}

#[utoipa::path(
    post, path = "/v1/offers/current/accept", tag = "offers", operation_id = "acceptCurrentOffer",
    description = "Candidate offer page contract preview. Public, with the link's token. Requires Origin. An identical retry of an accepted offer answers 200.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    request_body = AcceptOfferRequest,
    responses(
        (status = 200, description = "Accepted.", body = OfferState),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-expired or offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A digest or version that is not current, no agreement, or the name's length.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn accept_current_offer() {}

#[utoipa::path(
    post, path = "/v1/offers/current/decline", tag = "offers", operation_id = "declineCurrentOffer",
    description = "Candidate offer page contract preview. Public, with the link's token. Requires Origin.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, from the link."), ("Offer-Proof" = Option<String>, Header, description = "The proof grant of a phone-bound offer.")),
    request_body = DeclineOfferRequest,
    responses(
        (status = 200, description = "Declined.", body = OfferState),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Offer-expired or offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn decline_current_offer() {}

#[utoipa::path(
    get, path = "/v1/offers/current/proof", tag = "offers", operation_id = "getOfferProofPrompt",
    description = "Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. It answers 200 only for an entry credential of the current link version, with phone delivery, a current contact binding and a candidate who is not anonymized; a plain offer link token is refused. Sent, expired, withdrawn and answered offers, a lapsed phone enrollment and a number that is now shared all answer the same 200, byte for byte, so the response does not tell them apart.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, the entry credential.")),
    responses(
        (status = 200, description = "Show the code prompt.", body = OfferProofPrompt, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token: one body for every refusal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_offer_proof_prompt() {}

#[utoipa::path(
    post, path = "/v1/offers/current/proof/request", tag = "offers",
    operation_id = "requestOfferProof",
    description = "Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. Requires Origin. The answer is the same whether or not a code was sent.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, the entry credential.")),
    responses(
        (status = 202, description = "Acknowledged.", body = OfferProofRequested, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn request_offer_proof() {}

#[utoipa::path(
    post, path = "/v1/offers/current/proof/verify", tag = "offers",
    operation_id = "verifyOfferProof",
    description = "Candidate offer page contract preview. Public, with the entry token of a phone-bound offer. Requires Origin.",
    params(("Authorization" = String, Header, description = "`Offer <token>`, the entry credential.")),
    request_body = VerifyOfferProof,
    responses(
        (status = 200, description = "The proof grant.", body = OfferProofGrant, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token: one body for every refusal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn verify_offer_proof() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        send_offer,
        resend_offer,
        share_offer,
        get_current_offer,
        accept_current_offer,
        decline_current_offer,
        get_offer_proof_prompt,
        request_offer_proof,
        verify_offer_proof,
    ),
    components(schemas(OfferDelivery, OfferLinkDelivery, OfferCodeRequestOutcome))
)]
struct OfferContract;

/// Adds the unserved operations, marked `x-contract-only`, and the shared schemas.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = OfferContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post].into_iter().flatten() {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
