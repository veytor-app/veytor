# Screening over WhatsApp

This page sets up the WhatsApp Cloud API channel of asynchronous screening and shows how to
[run a screening](#run-a-screening). Read [What to expect in 1.0.0](#what-to-expect-in-100) before
you start one. The settings shared by every screening channel are in [Configuration](configuration.md#screening-messaging-settings) and [Screening hash key](configuration.md#screening-hash-key).

## Where WhatsApp is offered

The country of the **job** decides which channels a screening can use. It is the job's location
country (`location_country_code`), which is the business unit's country when the job was created
without one. The candidate's country and the unit's country do not change it.

WhatsApp is not offered for jobs in the United States, and 1.0.0 has no other screening channel
there. For such a job, a start answers `409` with the code `messaging-channel-unavailable`, and
`channels` lists `sms` and `email` as `not_configured`. A start that asks for `whatsapp` answers
the same code, and lists `whatsapp` as `unavailable`.

## 1. Create the Meta app

1. In [Meta for Developers](https://developers.facebook.com/), create a business app and add the WhatsApp product.
2. Note the **WhatsApp Business Account ID** and the **phone number ID** of the sending number.
3. Create a system user in Meta Business Suite with access to that business account, and generate a permanent **access token** with the `whatsapp_business_messaging` and `whatsapp_business_management` permissions.
4. Copy the **app secret** of the app. It signs every webhook. Use one app, and therefore one app secret, for one Veytor organization.

## 2. Register the message templates

Register both templates in each language, with category *utility*, and wait for Meta to approve them. The body must be exactly the text below; `{{1}}`, `{{2}}`, and so on are the variables Veytor fills in.

The opening template has two **quick reply** buttons labelled `1` and `2`. `1` grants the two consents that the text names; `2` keeps the screening to people. The text says that AI may transcribe and score the answers, which [1.0.0 does not do](#what-to-expect-in-100). Veytor checks the opening template when the account is saved and refuses one that is missing, not approved, or different. The resume template has no buttons; Veytor does not check it, so register it exactly as shown.

### Opening, English (`en_US`)

```text
Hello! {{1}} would like to ask you {{2}} short questions about the {{3}} role in this chat. You can answer the questions by text or voice note. Privacy notices and details: {{4}}
Reply 1 to take part and let AI transcribe and score your answers, or reply 2 to take part with only people reviewing your answers. Choosing 1 also grants the AI evaluation and interview transcription consents, which let {{5}} use AI to evaluate your data and transcribe your interviews until you withdraw them in the privacy portal; the link shows how. You can reply STOP at any time to stop these messages.
```

Variables, in order: `{{1}}` organization name, `{{2}}` question count, `{{3}}` job title, `{{4}}` link, `{{5}}` organization name.

### Opening, Portuguese (`pt_BR`)

```text
Olá! {{1}} gostaria de fazer {{2}} perguntas rápidas sobre a vaga de {{3}} neste chat. Você pode responder às perguntas por texto ou mensagem de voz. Avisos de privacidade e detalhes: {{4}}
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

### Upgrade from 1.0.0

Register the new opening bodies in both languages under a new template name. Keep the existing approved templates available for sessions already in progress. Wait for Meta to approve both new bodies, then switch the account's opening template to the new name. Until the switch, existing accounts can still send the old opening. New template validation requires the exact bodies and quick replies above.

With 1.1.0, a voice note can answer a question. Choice 2 keeps the recording for human review. A voice note at the choice step grants no consent. The candidate still chooses with a button or a bound reply.

## 3. Add the account and the webhook

1. Create the account. Permission: `messaging.manage` (an Owner or Admin with a session; an API key
   cannot do it). First set `ORIGIN` and sign in with the command under
   [Run a screening](#run-a-screening), which saves the session cookie in `session.cookies`. Set
   `PHONE_NUMBER_ID` and `BUSINESS_ACCOUNT_ID` to the IDs from [step 1](#1-create-the-meta-app), and
   `OPENING_TEMPLATE` and `RESUME_TEMPLATE` to the names you gave the two templates. The prompts
   take the access token and the app secret, so neither is typed into a command:

   ```sh
   read -r -s -p "Access token: " ACCESS_TOKEN
   read -r -s -p "App secret: " APP_SECRET
   curl --fail-with-body -X POST "$ORIGIN/v1/messaging/accounts" \
     -b session.cookies \
     -H "Origin: $ORIGIN" \
     -H "Content-Type: application/json" \
     --data-binary @- <<JSON
   {
     "kind": "whatsapp",
     "display_name": "Screening",
     "sender_id": "$PHONE_NUMBER_ID",
     "provider_account_id": "$BUSINESS_ACCOUNT_ID",
     "access_secret": "$ACCESS_TOKEN",
     "webhook_secret": "$APP_SECRET",
     "templates": {
       "opening": {"name": "$OPENING_TEMPLATE", "languages": {"en-US": "en_US", "pt-BR": "pt_BR"}},
       "resume": {"name": "$RESUME_TEMPLATE", "languages": {"en-US": "en_US", "pt-BR": "pt_BR"}}
     }
   }
   JSON
   unset ACCESS_TOKEN APP_SECRET
   ```

   Veytor checks the number, the token, and the opening templates with Meta.
2. The response carries `webhook_url` and, this one time, `verify_token`.
3. In the app's WhatsApp configuration, set the callback URL to `webhook_url` and the verify token to `verify_token`, then subscribe to the `messages` field.

The webhook URL is `PUBLIC_ORIGIN/v1/webhooks/messaging/whatsapp_cloud/{account_id}` and must be reachable from the internet over HTTPS. The reverse proxy must pass the body and the `X-Hub-Signature-256` header through unchanged, and accept bodies of 1 MiB.

## Interview messages

Interview scheduling uses the same WhatsApp account, webhook, and settings as screening. It sends
four messages: the invitation, the confirmation, and a cancellation by the team to a candidate who
has no email address, and the reminders to a candidate who chose WhatsApp on the booking page.

- The messages also need the email settings, because a reminder that cannot go by WhatsApp goes by
  email.
- WhatsApp is offered by the country of the job, as above, and never to a number that sent a stop
  word.
- The invitation carries the booking link, so it goes only to an enrolled phone. No other message
  carries it.
- **SMS.** Veytor has no SMS provider yet, so a deployment offers WhatsApp only. The SMS texts and
  their delivery are tested against a fake channel.

Register these templates too, with category *utility* and no buttons. Veytor does not check them,
so register each body exactly as shown. A message whose template is not set on the account does not
go by WhatsApp: a reminder then goes by email, and an invitation is left for staff to share.

### `interview_invitation`

```text
{{1}} invites you to schedule your interview for the {{2}} role. Choose a time here: {{3}} The link is personal, so do not forward it.
```

```text
{{1}} convida você a agendar sua entrevista para a vaga de {{2}}. Escolha um horário aqui: {{3}} O link é pessoal, então não o encaminhe.
```

Variables, in order: `{{1}}` organization name, `{{2}}` job title, `{{3}}` booking link.

### `interview_confirmation`

```text
Your interview for the {{1}} role is booked for {{2}}. Video link: {{3}} Contact the team if you cannot attend.
```

```text
Sua entrevista para a vaga de {{1}} está marcada para {{2}}. Link do vídeo: {{3}} Fale com a equipe se não puder participar.
```

Variables, in order: `{{1}}` job title, `{{2}}` start, `{{3}}` video link.

### `interview_cancelled`

```text
The team cancelled your interview for the {{1}} role on {{2}}. Contact the team if you have questions.
```

```text
A equipe cancelou sua entrevista para a vaga de {{1}} em {{2}}. Fale com a equipe se tiver dúvidas.
```

Variables, in order: `{{1}}` job title, `{{2}}` start.

### `interview_reminder`

```text
Reminder of your interview for the {{1}} role: {{2}}. Video link: {{3}} Reply STOP to stop these messages.
```

```text
Lembrete da sua entrevista para a vaga de {{1}}: {{2}}. Link do vídeo: {{3}} Responda PARAR para não receber mais estas mensagens.
```

Variables, in order: `{{1}}` job title, `{{2}}` start, `{{3}}` video link.

Add them to the account's `templates` as `interview_invitation`, `interview_confirmation`,
`interview_cancelled`, and `interview_reminder`, each with the name and languages you registered,
as `opening` and `resume` in [step 3](#3-add-the-account-and-the-webhook). The `templates` of an
update replace the whole set, so send `opening` and `resume` with them.

## Run a screening

In 1.0.0 the app has no screen for screening: use the API. An Owner or Admin can make every call
below. The other roles that can are named at each step.

You need a job that is neither closed nor filled, and an application to it from a candidate who has
a phone number and agreed to be messaged on it. Set `ORIGIN` to your `PUBLIC_ORIGIN`, sign in, and
keep the session cookie. Every request that changes something must carry `ORIGIN` in its `Origin`
header.

```sh
read -r -s -p "Password: " PASSWORD
curl --fail-with-body -X POST "$ORIGIN/v1/auth/sessions" \
  -c session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  --data-binary @- <<JSON
{"organization_slug": "$ORGANIZATION_SLUG", "email": "$EMAIL", "password": "$PASSWORD"}
JSON
```

If your password contains `"` or `\`, escape it as JSON requires.

Take the IDs from these lists, and set `UNIT_ID`, `JOB_ID`, `CANDIDATE_ID`, and `APPLICATION_ID`:

```sh
curl --fail-with-body "$ORIGIN/v1/business-units" -b session.cookies
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/jobs" -b session.cookies
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/candidates" -b session.cookies
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/candidates/$CANDIDATE_ID/applications" -b session.cookies
```

### 1. Save the job's questions

Permission: `jobs.manage` (also the recruiter of the unit). Send 1 to 10 questions, each with 1 to
5 criteria that say what a good answer contains. The body replaces the whole set.

```sh
curl --fail-with-body -X PUT "$ORIGIN/v1/business-units/$UNIT_ID/jobs/$JOB_ID/screening-questions" \
  -b session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  -d '{"questions": [
        {"text": "Which tool did you use most in your last role?",
         "criteria": [{"text": "Names a tool and says what it was used for"}]},
        {"text": "When can you start?",
         "criteria": [{"text": "Gives a date or a notice period"}]}
      ]}'
```

### 2. Enroll the candidate's phone

Permission: `privacy.manage` (Owner or Admin only). Do this only after you checked the person's
identity and that the person holds the phone number on the candidate record. A `1` can grant a
consent only when the number was enrolled **before** the screening was started, and enrolled less
than 12 months ago. It also grants nothing while another candidate record holds the same number.
Without the enrollment the screening still runs, and a `1` grants nothing.

Read the candidate and set `PHONE_REVISION` to its `phone_revision`:

```sh
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/candidates/$CANDIDATE_ID" -b session.cookies
```

`received_on` is the day you checked the person, and `received_via` is `in_person`, `phone_call`,
`letter`, or `other`:

```sh
curl --fail-with-body -X POST "$ORIGIN/v1/business-units/$UNIT_ID/candidates/$CANDIDATE_ID/phone-enrollment" \
  -b session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  -d '{"identity_checked": true, "phone_checked": true, "received_via": "in_person",
       "received_on": "'"$(date -u +%F)"'", "phone_revision": '"$PHONE_REVISION"'}'
```

### 3. Look up the channels

Permissions: `applications.manage` and `candidates.pii.read` (also the recruiter and the hiring
manager of the unit).

```sh
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/applications/$APPLICATION_ID/screening/channels" -b session.cookies
```

WhatsApp can be used when its entry has `"available": true`. Otherwise `reason` says why:

- `not_configured`: no active account, or a setting is missing.
- `no_address`: no usable phone number.
- `suppressed`: the person asked to stop.
- `address_busy`: the number has an open screening for another application. Only an Owner, an Admin
  or an organization-wide `admin` API key gets this reason.
- `unavailable`: the number cannot be used now, and your role may not learn why. Staff who work in
  single business units get it in three cases:
  - The number has an open screening for another application, in any unit.
  - The person asked to stop during a screening of a unit that is not theirs.
  - The person asked to stop when the number had no open screening, for example after a screening had
    ended. Such a stop belongs to no unit, so staff of the unit that ran the screening get
    `unavailable` too.

  An Owner, an Admin or an organization-wide `admin` API key gets the exact reason from the same call.

`email` is listed too, and is `not_configured` in 1.0.0.

### 4. Start the screening

Permissions: as in step 3. `contact_attestation` is your statement that the candidate agreed to
receive messages on this number.

Do not start a screening for a candidate whose erasure is `scheduled`, which means that it waits
behind a legal hold, and [cancel](#6-cancel-a-screening) one that is already open. 1.0.0 does
neither by itself: a new screening can be started, an open one goes on, and a `1` from the
candidate gets no reply. This call lists those requests, each with its `candidate_id` and
`business_unit_id` (permission `privacy.read`: Owner or Admin):

```sh
curl --fail-with-body "$ORIGIN/v1/privacy-requests?kind=erasure&status=scheduled" -b session.cookies
```

To find an open screening, list the candidate's applications as shown above, then the sessions of
each application:

```sh
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/applications/$APPLICATION_ID/screening-sessions" -b session.cookies
```

To start a screening:

```sh
curl --fail-with-body -X POST "$ORIGIN/v1/business-units/$UNIT_ID/applications/$APPLICATION_ID/screening-sessions" \
  -b session.cookies \
  -H "Origin: $ORIGIN" \
  -H "Content-Type: application/json" \
  -d '{"channel": "whatsapp", "contact_attestation": true}'
```

The response is the session. Set `SESSION_ID` to its `id`. The candidate gets the opening message.

### 5. Read the screening

Permission: `screening.read` (also the recruiter and the hiring manager of the unit).

```sh
curl --fail-with-body "$ORIGIN/v1/business-units/$UNIT_ID/screening-sessions/$SESSION_ID" -b session.cookies
```

`status` goes from `initiated` to `awaiting_consent`, `in_question_loop`, and `completed`. A
screening can also end as `opted_out`, or as `expired`, with the reason in `end_reason`: a
cancelled one reads `cancelled`.
`ai_review` is `granted` or `declined` after the candidate chose, and `ai_review_refusal` is
`number_unverified` when a `1` granted nothing. `timeline` holds the messages, with the answers in
`body`.

### 6. Cancel a screening

Permission: `applications.manage`. Only an open screening can be cancelled: a `completed` or
otherwise ended one answers `409`. Nothing pending is sent.

```sh
curl --fail-with-body -X POST "$ORIGIN/v1/business-units/$UNIT_ID/screening-sessions/$SESSION_ID/cancel" \
  -b session.cookies \
  -H "Origin: $ORIGIN"
```

When you are done, sign out and remove the cookie file:

```sh
curl -X DELETE "$ORIGIN/v1/auth/sessions/current" -b session.cookies -H "Origin: $ORIGIN"
rm session.cookies
```

## What to expect in 1.0.0

In 1.1.0 all of these points still hold, except that the next message can no longer take up to
about a minute more: Veytor still waits at least `SCREENING_TURN_DEBOUNCE_SECONDS`.

- **The next message can be slow.** After an answer, Veytor waits at least
  `SCREENING_TURN_DEBOUNCE_SECONDS` before the next question, or the closing message, and can take
  up to about a minute more. Versions after 1.0.0 do not have this extra minute.
- **A typed `1` or `2` is not taken.** The choice counts only when the candidate taps a button, or
  answers the opening message with WhatsApp's reply function. Otherwise Veytor sends the opening
  again, at most twice, and then nothing more. The session stays in `awaiting_consent`, and the
  messages that did not count are in its `timeline` with the role `ignored`. Staff cannot record the
  choice for the candidate. Tell the candidate, outside Veytor, to tap a button on the opening
  message: the session still accepts it. If nothing counts within `SCREENING_REPLY_DAYS` of the last
  opening, the session expires. You can also cancel it and start a new one.
- **No answer is transcribed or scored.** The opening message says that AI may transcribe and score
  the answers. 1.0.0 does neither: people read the typed answers.
- **A voice note is not an answer.** The opening message asks for text only. If a candidate sends a
  voice note anyway, nothing answers it and it is not downloaded, so staff cannot hear it. The
  session's `timeline` lists it with `content_kind` `audio` and the role `ignored`. Tell the
  candidate, outside Veytor, to type the answer. A voice note does not extend the reply deadline:
  without a typed answer the session expires with the reason `no_reply`.
- **A `1` still has effects.** From an enrolled number it records both consents, AI evaluation and
  interview transcription. The AI evaluation consent is used at once for the candidate's resume:
  the parses that waited for it start, and so does the scoring. Know this before you start a
  screening. A candidate with an email address on the candidate record can withdraw the consents in
  the privacy portal. A candidate with only a phone number [cannot sign in there](../releases/v1.md#known-limits)
  and has to ask your organization: an Owner or Admin checks the person's identity, then records the
  withdrawal of each consent on the candidate's page, with **Record consent withdrawal**.

## Settings

| Variable | Use |
| :--- | :--- |
| `SCREENING_PAGE_TOKEN_KEY` | 32 random bytes in standard base64, for the candidate's screening link and the choice buttons. Without it, screening messaging is not configured. Changing it invalidates every link and button already sent: there is no previous-key setting, so change it only when no session is open, or expect candidates of open sessions to be unable to use them. |
| `SCREENING_REPLY_DAYS` | Days a candidate has to reply before the session expires: 1 to 30, default 7. |
| `SCREENING_UPLOAD_START_SECONDS` | Seconds allowed to start a voice note upload after committing its intent, 1 to 60, default 60. |
| `SCREENING_UPLOAD_REQUEST_SECONDS` | Seconds allowed for the upload itself, 1 to 120, default 120. |
| `SCREENING_UPLOAD_RECONCILE_MINUTES` | Minimum age of an unfinished upload before cleanup after the session ends, 1 to 1440, default 30. A second deletion runs one interval later. |
| `SCREENING_TURN_DEBOUNCE_SECONDS` | Seconds Veytor waits at least for further messages of the same answer: 0 to 60, default 10. In 1.0.0 the next question can take [up to about a minute more](#what-to-expect-in-100). |
| `WHATSAPP_GRAPH_BASE_URL` | The Graph API, default `https://graph.facebook.com/v21.0`. A version below `v21.0`, or plain HTTP to another machine, stops the server at startup. |
| `WHATSAPP_MEDIA_HOSTS` | Comma-separated hosts that voice notes may be downloaded from, default `lookaside.fbsbx.com`. 1.0.0 downloads no voice note. The access token is sent only to these hosts and to the Graph API, only over HTTPS, and redirects are not followed. |

## The candidate's link

Every screening message carries `PUBLIC_ORIGIN/screening/open#token=…`. The page needs no sign-in and changes nothing. It shows the organization and the job, the recorded choice, how to stop, how to withdraw the AI consents, and the privacy notices, with the business unit's privacy contact when it has one. It stays readable after the screening has ended. It stops working after a correction of the candidate's contact or an erasure. A changed `SCREENING_PAGE_TOKEN_KEY` breaks every link already sent.

## Delivery guarantee

Each message is sent at least once and at most 5 times. The Cloud API takes no idempotency key, so a candidate can receive a message again when Meta accepted it and Veytor did not learn that: a server stops before the result is recorded, or the request times out before Meta's answer arrives. When Meta answers with a success status, Veytor records the result, and tries up to four times if the database refuses the write. One case still repeats the message: no try succeeds, because the database stays unavailable or the server stops first. The message is then sent again when its 45-second claim expires. A success status whose answer cannot be read is not retried.

Such an unreadable answer carries no message ID, so Veytor cannot match Meta's later receipts for that message. If the candidate's opt-out arrives only as a receipt for it, the opt-out is lost: a redelivery matches nothing either. A stop word that the candidate sends in the chat still works.

A receipt that reports a failure, such as the candidate's opt-out, can arrive before the result of its send is recorded. While the account has a send in progress, Veytor answers such a receipt for an unknown message with `503`, so that Meta delivers it again.

A free-form message is sent only within 24 hours of the candidate's last message. After that, Veytor sends the resume template, and the candidate's reply continues the screening where it stopped.
