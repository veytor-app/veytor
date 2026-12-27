# Screening over WhatsApp

This page sets up the WhatsApp Cloud API channel of asynchronous screening. The settings shared by every screening channel are in [Configuration](configuration.md#screening-messaging-settings) and [Screening hash key](configuration.md#screening-hash-key).

## 1. Create the Meta app

1. In [Meta for Developers](https://developers.facebook.com/), create a business app and add the WhatsApp product.
2. Note the **WhatsApp Business Account ID** and the **phone number ID** of the sending number.
3. Create a system user in Meta Business Suite with access to that business account, and generate a permanent **access token** with the `whatsapp_business_messaging` and `whatsapp_business_management` permissions.
4. Copy the **app secret** of the app. It signs every webhook. Use one app, and therefore one app secret, for one Veytor organization.

## 2. Register the message templates

Register both templates in each language, with category *utility*, and wait for Meta to approve them. The body must be exactly the text below; `{{1}}`, `{{2}}`, and so on are the variables Veytor fills in.

The opening template has two **quick reply** buttons labelled `1` and `2`. `1` lets AI transcribe and score the answers and grants the two consents; `2` keeps the screening to people. Veytor checks the opening template when the account is saved and refuses one that is missing, not approved, or different. The resume template has no buttons; Veytor does not check it, so register it exactly as shown.

### Opening, English (`en_US`)

```text
Hello! {{1}} would like to ask you {{2}} short questions about the {{3}} role, in this chat, by text or voice note. Privacy notices and details: {{4}}
Reply 1 to take part and let AI transcribe and score your answers, or reply 2 to take part with only people reviewing your answers. Choosing 1 also grants the AI evaluation and interview transcription consents, which let {{5}} use AI to evaluate your data and transcribe your interviews until you withdraw them in the privacy portal; the link shows how. You can reply STOP at any time to stop these messages.
```

Variables, in order: `{{1}}` organization name, `{{2}}` question count, `{{3}}` job title, `{{4}}` link, `{{5}}` organization name.

### Opening, Portuguese (`pt_BR`)

```text
Olá! {{1}} gostaria de fazer {{2}} perguntas rápidas sobre a vaga de {{3}}, neste chat, por texto ou áudio. Avisos de privacidade e detalhes: {{4}}
Responda 1 para participar e deixar a IA transcrever e avaliar suas respostas, ou responda 2 para participar apenas com pessoas revisando suas respostas. Escolher 1 também concede os consentimentos de avaliação por IA e de transcrição de entrevistas, que permitem a {{5}} usar IA para avaliar seus dados e transcrever suas entrevistas até você retirá-los no portal de privacidade; o link mostra como. Você pode responder PARAR a qualquer momento para não receber mais estas mensagens.
```

Variables, in order: `{{1}}` organization name, `{{2}}` question count, `{{3}}` job title, `{{4}}` link, `{{5}}` organization name.

### Resume, English (`en_US`)

```text
Hello again! You have not finished the screening for the {{1}} role at {{2}}. Reply to this message to continue. Details: {{3}}
```

Variables, in order: `{{1}}` job title, `{{2}}` organization name, `{{3}}` link.

### Resume, Portuguese (`pt_BR`)

```text
Olá novamente! Você ainda não terminou a triagem para a vaga de {{1}} em {{2}}. Responda esta mensagem para continuar. Detalhes: {{3}}
```

Variables, in order: `{{1}}` job title, `{{2}}` organization name, `{{3}}` link.

## 3. Add the account and the webhook

1. Create the account with `POST /v1/messaging/accounts`: `kind` `whatsapp`, the phone number ID as `sender_id`, the business account ID as `provider_account_id`, the access token as `access_secret`, the app secret as `webhook_secret`, and the template names with their language codes. Veytor checks the number, the token, and the opening templates with Meta.
2. The response carries `webhook_url` and, this one time, `verify_token`.
3. In the app's WhatsApp configuration, set the callback URL to `webhook_url` and the verify token to `verify_token`, then subscribe to the `messages` field.

The webhook URL is `PUBLIC_ORIGIN/v1/webhooks/messaging/whatsapp_cloud/{account_id}` and must be reachable from the internet over HTTPS. The reverse proxy must pass the body and the `X-Hub-Signature-256` header through unchanged, and accept bodies of 1 MiB.

## Settings

| Variable | Use |
| :--- | :--- |
| `SCREENING_PAGE_TOKEN_KEY` | 32 random bytes in standard base64, for the candidate's screening link and the choice buttons. Without it, screening messaging is not configured. Changing it invalidates every link and button already sent: there is no previous-key setting, so change it only when no session is open, or expect candidates of open sessions to be unable to use them. |
| `SCREENING_REPLY_DAYS` | Days a candidate has to reply before the session expires: 1 to 30, default 7. |
| `SCREENING_TURN_DEBOUNCE_SECONDS` | Seconds the next question waits for further messages of the same answer: 0 to 60, default 10. |
| `WHATSAPP_GRAPH_BASE_URL` | The Graph API, default `https://graph.facebook.com/v21.0`. A version below `v21.0`, or plain HTTP to another machine, stops the server at startup. |
| `WHATSAPP_MEDIA_HOSTS` | Comma-separated hosts that voice notes may be downloaded from, default `lookaside.fbsbx.com`. The access token is sent only to these hosts and to the Graph API, only over HTTPS, and redirects are not followed. |

## The candidate's link

Every screening message carries `PUBLIC_ORIGIN/screening/open#token=…`. The page needs no sign-in and changes nothing. It shows the organization and the job, the recorded choice, how to stop, how to withdraw the AI consents, and the privacy notices, with the business unit's privacy contact when it has one. It stays readable after the screening has ended. It stops working after a correction of the candidate's contact or an erasure. A changed `SCREENING_PAGE_TOKEN_KEY` breaks every link already sent.

## Delivery guarantee

Each message is sent at least once and at most 5 times. The Cloud API takes no idempotency key, so a candidate can receive a message again when Meta accepted it and Veytor did not learn that: a server stops before the result is recorded, or the request times out before Meta's answer arrives. When Meta answers with a success status, Veytor records the result, and tries up to four times if the database refuses the write. One case still repeats the message: no try succeeds, because the database stays unavailable or the server stops first. The message is then sent again when its 45-second claim expires. A success status whose answer cannot be read is not retried.

Such an unreadable answer carries no message ID, so Veytor cannot match Meta's later receipts for that message. If the candidate's opt-out arrives only as a receipt for it, the opt-out is lost: a redelivery matches nothing either. A stop word that the candidate sends in the chat still works.

A receipt that reports a failure, such as the candidate's opt-out, can arrive before the result of its send is recorded. While the account has a send in progress, Veytor answers such a receipt for an unknown message with `503`, so that Meta delivers it again.

A free-form message is sent only within 24 hours of the candidate's last message. After that, Veytor sends the resume template, and the candidate's reply continues the screening where it stopped.
