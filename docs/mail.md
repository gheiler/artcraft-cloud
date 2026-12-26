# Mail (optional)

artcraftCloud does not include a mail server. It connects to a [Stalwart](https://stalw.art)
server (1.x, the JMAP management API) over HTTP, creates mailboxes there for the people you give an
email address, and lets [MailCraft](https://github.com/UCSLabs/mailcraft) open each person's
mailbox without a password. Each mailbox's password is the person's artcraftCloud password, so
they can also use it in any other mail app (IMAP/SMTP). The compose file has an opt-in `mail` profile that runs Stalwart in its
own container (`docker compose --profile mail up -d`). Stalwart is AGPL-3.0; it is never linked into
artcraftCloud, which stays MIT OR Apache-2.0.

**Trust.** MailCraft comes from UCSLabs, not from the ArtCraft project, and runs on the same
origin as the rest of artcraftCloud (it can call the API as the signed-in person, like every app
here). Trusting it is a deliberate, approved choice: its web builds are installed only when they
carry a valid ed25519 signature from MailCraft's release key, pinned in artcraftCloud's catalog
(`crates/types/src/lib.rs`), exactly like the ArtCraft apps.

## Will my mail land in spam?

It will if you send straight from a home or dynamic IP. Those ranges are on Spamhaus PBL, most ISPs
block outbound port 25, and you cannot set the reverse DNS. Before you switch the profile on, check
you have all of these:

- **A static IP with reverse DNS (PTR)** that matches the mail host name (a VPS, not a home line).
- **Port 25 open both ways** at the provider (many clouds block it until you ask).
- **SPF**, **DKIM** (Stalwart generates the key) and **DMARC** records in DNS.
- **TLS** on SMTP (Stalwart can get a Let's Encrypt certificate).
- **A smarthost for outbound mail** (an EU transactional relay, for example) while the new IP has
  no reputation. Microsoft in particular rejects new IPs. Stalwart can route outbound mail through
  the relay and still receive mail directly.

Memory: Stalwart idles around 55 MB, but its default caches can grow past 2 GB. Set the
`mem_limit` in compose and lower the cache sizes in Stalwart's settings on small hosts.

## With the cloud-init recipe: nothing to do

The VPS recipe (`deploy/cloud-init/artcraft-cloud.yaml`, also used by the artcraftcloud.com deploy
wizard) sets up mail by itself when `ARTCRAFT_MAIL=1`. You don't need SSH or Stalwart's admin
UI. Its `mail-setup.sh`:

1. Starts Stalwart with a one-time setup login (`STALWART_RECOVERY_ADMIN` in `/opt/artcraft/.env`).
2. Finishes Stalwart's first-run setup through its API (`x:Bootstrap/set`), with host name
   `mail.<your domain>`, mail domain `<your domain>` and DKIM keys.
3. Restarts Stalwart and renames the administrator it created from `admin@<domain>` to
   `mailadmin@<domain>`, because `admin@<domain>` is the mailbox of artcraftCloud's own admin.
4. Uses that administrator once to make an API key, and stores only that key in artcraftCloud
   (encrypted).
5. Removes the setup login again, because it is a full-access login while set.

Then everyone has a mailbox without anyone asking (see *Mailboxes come by themselves* below): the
admin's is `admin@<domain>`, and MailCraft opens it straight away. **Mail** lists the DNS records
to publish so mail from outside arrives.

## Adding mail later, from the Mail page

If mail was left off when the server was created (`ARTCRAFT_MAIL=0`), the super admin opens
**Mail** and presses **Add mail**. No SSH is needed:

1. The page asks for a short confirmation with the spam notes above.
2. artcraftCloud stores the choice in its database and writes a request to
   `data/mail/request.json`. The stored choice is the source of truth; `ARTCRAFT_MAIL=1` in the
   environment only seeds it on installs that turned mail on when they were deployed (the recipe
   passes it into the container).
3. On the host, `artcraft-mail.path` sees the request and starts `artcraft-mail.service`, which runs
   `/opt/artcraft/mail-enable.sh`. That script sets `ARTCRAFT_MAIL=1` in `/opt/artcraft/.env`, opens
   ports 25, 465 and 993 in ufw, starts the Stalwart container and runs `mail-setup.sh` (the steps
   listed above). The app itself never gets the Docker socket.
4. The script reports progress and errors to `data/mail/status.json`, which the page shows. When
   it is done, **Mail** lists the domain with the DNS records to publish.

Every step is safe to repeat, so after an error **Try again** runs the same setup again. When a
run fails, the page shows the error with **View details**: a popup with the end of the log (the
last 64 KiB of `/var/log/artcraft-mail.log`, with passwords and keys removed), which the script
copies to `data/mail/setup.log`, and a **Copy** button. Only the super admin can read or start
this (`GET/POST /api/mail/setup`, `GET /api/mail/setup/log`).

### Turning mail off again

While a mail server is connected on a server set up with the recipe, **Mail** shows **Mail on
this server** with **Turn off mail**. After a confirmation that explains what happens, no SSH is
needed:

1. artcraftCloud writes a request with `"action": "disable"` to `data/mail/request.json`.
2. `artcraft-mail.path` starts `mail-enable.sh`, which sets `ARTCRAFT_MAIL=0` in
   `/opt/artcraft/.env`, disconnects artcraftCloud from the mail server and stores the choice
   *off* in the database (`artcraft-cloud mail disconnect`), stops and removes the Stalwart
   container, and removes the ufw rules for ports 25, 465 and 993.
3. **No mail is deleted:** the container's volumes (`stalwart-data`, `stalwart-config`) stay, so
   the mailboxes and their mail are kept, and people's email addresses stay in artcraftCloud.
4. Progress and errors go to `data/mail/status.json`; a failure shows **View details** and
   **Try again**, as for adding mail.

Afterwards **Mail** offers **Add mail** again, which starts the same mail server with the kept
mailboxes. If adding mail failed halfway (mail turned on, but not connected), **Turn off mail**
is offered there too.

**Docker Compose and Kubernetes:** *Disconnect* on the Mail page forgets the connection and
stores the choice *off*, so the page offers to add mail again; stop the Stalwart container
yourself if you no longer need it. *Disconnect* on a recipe server only forgets the connection
too; use **Turn off mail** to also stop the mail server.

**Mail needs your own domain.** If the server has none (it uses the `sslip.io` name the recipe
picks when `ARTCRAFT_DOMAIN` is empty, or runs on localhost), the page says so and does not start.

**Docker Compose and Kubernetes** have no host helper: the app cannot start containers there. The
Mail page then shows the short manual steps (`docker compose --profile mail up -d`, or
`stalwart.enabled=true` in the chart), and you connect Stalwart on the same page as described in
*Setting it up by hand* below.

### Servers set up with an older recipe

The Updates page updates artcraftCloud by switching the container image; the host scripts and
systemd units of the recipe (`update.sh`, `mail-setup.sh`, the units) live on the host, outside the
container. From 0.4.1 the image carries those host files (`/usr/share/artcraft/host`), and after a
successful server update `update.sh` copies newer ones onto the host and enables
`artcraft-mail.path`. But the `update.sh` already on a server from before 0.4.1 does not do this,
and the update *to* 0.4.1 is run by that old `update.sh`. So an older server gets the **Add mail**
button after the first server update that happens once 0.4.1 (or later) is running, or right away
if the recipe's host files are refreshed once by hand, as root, with the steps in
[updates.md](updates.md#servers-set-up-before-030) using the 0.4.1 recipe. Until then the Mail page
says the host scripts are from an older release, and mail can be added over SSH:

```sh
sudo sed -i 's/^ARTCRAFT_MAIL=.*/ARTCRAFT_MAIL=1/' /opt/artcraft/.env
sudo bash /opt/artcraft/install.sh
```

## Mailboxes come by themselves

With a mail server connected, artcraftCloud gives every person a mailbox `<username>@<domain>`,
whose password is their artcraftCloud password:

- **New people** (*People › Add person* without an email): when they are made, with the password
  the admin typed.
- **People made before mail was connected**, including the first admin: at their next sign-in (with
  the password they type), or the first time they open MailCraft (then the mailbox password follows
  at the next sign-in; MailCraft works already).
- **People with an email on a domain this server serves** get that address instead. People with an
  email elsewhere (`ana@gmail.com`) get none; MailCraft says why, and an admin can change it.

`<domain>` is `ARTCRAFT_MAIL_DOMAIN`, else the only domain Stalwart serves, else the one of
`ARTCRAFT_PUBLIC_URL` when it serves several. `ARTCRAFT_MAIL_AUTO=0` turns this off; mailboxes are
then handed out in People as before. A mailbox name that already exists on Stalwart and was not
made by artcraftCloud is never taken over: that person gets none, and the reason is logged.

**MailCraft never starts with its sample mailbox.** Without a mailbox its page says why (mail not
connected, email on another domain, …) with a link to look around with sample mail (`?sample`,
which saves nothing). A browser that still has MailCraft's sample from before drops it the first
time it opens the person's mailbox.

**Which login is which:**

| Login | Used for | Where it is |
| --- | --- | --- |
| artcraftCloud admin (`admin`) | artcraftCloud itself, in the browser | Shown once by the wizard; `/root/artcraft-admin-password.txt` |
| A person's artcraftCloud login | artcraftCloud, and their mailbox in any mail app (address + same password) | Set in People |
| Stalwart administrator (`mailadmin@<domain>`; `admin@<domain>` on servers set up before 0.2.0) | Only Stalwart's own admin UI (relay, spam, advanced settings) | `/root/artcraft-mail-admin.txt` (0600) |
| Server root | SSH and maintenance | Your SSH key, or the root password your host emailed |

The artcraftCloud admin login **does not work in Stalwart**, and the Stalwart administrator does not
work in artcraftCloud: they are separate accounts on separate servers. That is why signing in to
**Mail › Admin account** with the artcraftCloud login fails with "the mail server refused the
credential".

If the setup could not finish (for example because the Stalwart image was still downloading), it
is retried every time `install.sh` runs. You can also run it on its own: `bash
/opt/artcraft/mail-setup.sh`. Its log is in `/var/log/artcraft-install.log`.

Still to do by hand: Stalwart's TLS certificate for `mail.<domain>`. Until one is set,
IMAP/SMTP use Stalwart's self-signed certificate, because Caddy holds ports 80 and 443 and so
Stalwart's own ACME cannot answer.

## Setting it up by hand (compose, Helm)

1. **Start Stalwart.** `docker compose --profile mail up -d`. On first start Stalwart is in
   *bootstrap mode* and prints a one-time admin password: `docker compose logs stalwart`. (Or pin one
   with `STALWART_RECOVERY_ADMIN=admin:<password>`; see the comment in `compose.yaml`. Remove it
   again once the permanent administrator exists: while it is set it is a full-access login.)
2. **Finish Stalwart's own setup** in its admin UI at `http://127.0.0.1:8081` (bound to localhost
   only; tunnel over SSH): host name, first domain, the permanent administrator, TLS and the relay.
   Until that is done Stalwart only answers its setup calls, and *Test connection* says so.
3. **Connect it in artcraftCloud.** Sign in as the super admin, open **Mail** in the sidebar:
   - *Server address*: Stalwart's HTTP address **as the artcraftCloud server reaches it**. With the
     compose profile that is `http://stalwart:8080`, which the page offers (it comes from
     `ARTCRAFT_MAIL_URL`; Helm: `mailUrl`, or the chart's own Stalwart). Plain HTTP is fine on the
     internal network; use `https://` when the mail server is elsewhere.
   - *Sign in with*: **API key (recommended, the default).** Sign in to Stalwart's web UI as
     **Stalwart's** administrator (the account from its setup wizard, e.g. `admin@example.com`; not
     your artcraftCloud login). Open *Account › Credentials › API Keys*, choose *Create*, enter a
     description such as `artcraftCloud`, set the permissions to *Inherit*, save, and copy the key
     (it starts with `API_` and is shown only once). Paste it here. A key
     can be revoked on its own and never exposes the admin password.
   - Or **Admin account (fallback)**: Stalwart's administrator name (e.g. `admin@example.com`) and password. With *Use this login
     once to create an API key* (on by default) artcraftCloud asks Stalwart for a key with that
     login, stores **only the key**, and forgets the password. Turn it off only if you must keep
     the admin login itself (it is then stored encrypted).
   - *Mail host for other apps* (optional): the host name people type into Thunderbird or a phone,
     e.g. `mail.example.com`. Empty means the MX host of their domain.
   - *Save*; the page tests the connection. The credential must be allowed to list, create and
     delete domains and accounts, change account passwords and give accounts app passwords:
     `sysDomainGet`, `sysDomainQuery`, `sysDomainCreate`, `sysAccountGet`, `sysAccountQuery`,
     `sysAccountCreate`, `sysAccountUpdate`, `sysAccountDestroy`, `impersonate`,
     `sysAppPasswordCreate`, `sysAppPasswordDestroy`. Stalwart's administrator role has them all;
     an API key with *Inherit* gets them from that account. (A key with a *Replace* list cannot
     manage ordinary accounts unless it holds every permission they have, so keep *Inherit*; for a
     narrower blast radius make a dedicated administrator account for artcraftCloud and create the
     key there.)
4. **Domains.** The same page lists Stalwart's domains and adds new ones. Each domain shows the DNS
   records Stalwart generated for it: MX, SPF, DKIM and DMARC first, then the optional ones
   (autoconfig, SRV, MTA-STS, TLS reporting). Publish them at your DNS provider.
5. **People.** In *People*, give someone an email address when you create them (or later with the
   *Email* button). When the address's domain is on the mail server, *Create the mailbox* is offered
   and on by default; artcraftCloud then creates the account in Stalwart, with the password you
   just typed for the person, and links it. An address on another domain is kept as the person's
   email only.

### Connecting from the command line (compose, Helm)

The same connection can be made without the browser, e.g. right after Stalwart's setup in a
provisioning script. The admin password is read from standard input, used once to create an API
key, and only the key is stored:

```sh
# compose
printf '%s\n' "$STALWART_ADMIN_PASSWORD" | docker compose exec -T artcraft-cloud \
  artcraft-cloud mail connect --url http://stalwart:8080 --admin admin --public-host mail.example.com
# Helm
printf '%s\n' "$STALWART_ADMIN_PASSWORD" | kubectl exec -i deploy/<release>-artcraft-cloud -- \
  artcraft-cloud mail connect --url http://<release>-artcraft-cloud-stalwart:8080 --admin admin
# or with a key you created yourself
STALWART_KEY=API_… artcraft-cloud mail connect --url http://stalwart:8080 --api-key-env STALWART_KEY
artcraft-cloud mail test
```

`mail connect` tests the stored credential and exits non-zero when it cannot manage mailboxes.

The credential is stored **encrypted** (ChaCha20-Poly1305 with a key derived from the data volume's
`secret.key`, which is made `0600`); the API never returns it, the page only shows that one is
stored. *Disconnect* forgets it and stores mail as off; nothing is deleted on the mail server.

## Passwords: one for artcraftCloud and the mailbox

A person's mailbox password **is their artcraftCloud password**. They sign in to any IMAP/SMTP mail
app with their email address and that password; *Settings › Account › Other mail apps* shows the
host, the ports (IMAP 993 and SMTP 465 over TLS; 587 with STARTTLS where it is turned on) and the
user name.

artcraftCloud keeps it in step by passing every change to Stalwart:

- **New person with a mailbox:** the account is created with the password the admin typed.
- **Mailbox added later** (*Email* button) or **mailboxes from before this version:** artcraftCloud
  does not know the plaintext password (it keeps only an Argon2 hash), so the account starts with a
  generated password and is marked *pending*. People shows "mail password at next sign-in". The
  next time the person signs in (or changes their password) the password they typed is set on the
  mailbox, in the background; sign-in does not wait for the mail server.
- **Changing your own password** (*Settings › Account*) and **an admin setting someone's
  password** (*People › Set password*) change artcraftCloud first and then Stalwart, and the answer
  says whether the mailbox followed.
- **If Stalwart cannot be reached** the artcraftCloud password still changes (you are not locked
  out of artcraftCloud because mail is down), the mailbox is marked *failed* with the reason, and
  the new password is kept **sealed** (ChaCha20-Poly1305, like the other secrets) only until the
  retry gets through. artcraftCloud retries every 5 minutes for a day and at every sign-in, and a
  retry that would set an outdated password (the person changed it again meanwhile) is dropped.
  The page tells the person that other mail apps still use the previous password; People shows
  "mail password not updated". The two never drift silently.
- There is no forced password change at first sign-in in artcraftCloud, so there is nothing else to
  pass on. `artcraft-cloud user create` makes accounts without email.

A password changed **in Stalwart's own web UI** is not seen by artcraftCloud; the two then differ
until the next change in artcraftCloud. Ask people to change it in artcraftCloud.

## How MailCraft gets in

MailCraft is a static web app that speaks JMAP. artcraftCloud serves it from the same origin and
answers both things it needs:

- **Which account.** artcraftCloud adds one script in front of MailCraft's own
  (`/api/mail/mailcraft.js`, per user, `no-store`). It sets `window.mailcraftJmap`, MailCraft's
  documented hook for sites that sign their users in themselves, naming the person's address and the
  session URL `<this origin>/jmap/session`.
- **Which credential.** Each mailbox gets a **Stalwart app password** named "artcraftCloud
  MailCraft" that artcraftCloud creates when it makes the mailbox (older mailboxes get one at the
  person's next sign-in), seals in its database, and never sends to a browser. The person's own
  password is never stored in plaintext, and the app password does not change when they change
  theirs. When MailCraft needs to sign in it calls the hook's `secret()`, which asks
  `POST /api/mail/token` (the person's normal session cookie) for a **15-minute token** bound to the
  user (HMAC with the server secret).
- **The proxy.** MailCraft sends its JMAP requests with that token to `/jmap/…` on artcraftCloud. The
  proxy checks the token, that the person is still enabled and still has the mailbox, and forwards
  the request to Stalwart with the mailbox's address and app password. Only `/jmap/…` is forwarded;
  the session's URLs are rewritten to this origin and the WebSocket capability is removed, so
  MailCraft talks plain HTTP through the proxy. No CORS setup is needed on Stalwart, and Stalwart
  never needs to be reachable from the internet over HTTP.

Why an app password, not the person's password? artcraftCloud would have to keep the plaintext
password to sign in with it, and every password change would briefly break MailCraft. The app
password is separate, can be seen and revoked in Stalwart (*Account › Credentials*), and is revoked
by artcraftCloud when the mailbox is unlinked. Why not hand it to MailCraft? It would sit in the
browser (MailCraft keeps accounts in `localStorage`) and outlive a disabled account; the token
expires in minutes and is checked against the account on every request.

## Disabling, unlinking and deleting

- **Disabling a person** suspends their mailbox on the mail server and keeps it and its mail.
  - The proxy refuses them, so MailCraft in artcraftCloud stops at once.
  - On Stalwart, artcraftCloud disables the account's `authenticate` and `emailSend` permissions
    (Stalwart v1.2.0 has no "enabled" flag on an account; this is how its admin UI suspends
    one). `authenticate` refuses every credential, the password and app passwords alike, so IMAP,
    SMTP submission, JMAP, CalDAV and the like all stop. `emailReceive` is left alone: mail sent
    to them is still delivered and waits for them.
  - artcraftCloud records which of the two permissions it added. A permission an admin had
    already disabled in Stalwart is not recorded, and enabling the person removes only what
    artcraftCloud added; when nothing else was set, the account goes back to inheriting its
    permissions.
  - `POST /api/users/{id}/disable` and `/enable` answer `{"mail": "none" | "synced" | "failed",
    "error"?}`. The change in artcraftCloud is made either way. When the mail server can't be
    reached, People shows "mailbox not suspended yet" (or "still suspended") with the error, and
    artcraftCloud tries again at start-up and every five minutes until the mail server matches.
    `artcraft-cloud user disable` on the command line is picked up the same way, by the running
    server's next check.
  - Enabling them again lifts the suspension, and every app signs in again with the same password.
- **Email › Unlink mailbox** (the default) only removes the link in artcraftCloud and revokes
  artcraftCloud's app password. The mailbox stays on the mail server with all its mail, and the
  person's password keeps working there. Linking the same address again is refused, so an existing
  mailbox is never taken over silently; delete or rename it in Stalwart first.
- **Email › Delete mailbox…** deletes the account and all its mail in Stalwart. It asks you to type the
  address, and the server checks it (`DELETE /api/users/{id}/mailbox` with `{"delete": true,
  "confirm": "<address>"}`).
- **Deleting the person** is not offered by artcraftCloud today; when it is, it will unlink, never
  delete mail.
- An address cannot be changed while a mailbox is linked; unlink first.

## Shared browsers

MailCraft keeps a copy of the mail it has fetched in the browser's `localStorage`
(`mailcraft.mailbox.v1`). artcraftCloud never uploads that key with the app's options, removes it
when a different person opens MailCraft in the same browser, and removes it on *Sign out*. Anyone
with the browser profile in between can still read it, as with any webmail cache.

## Upgrading Stalwart

The image is **pinned** (`docker.io/stalwartlabs/stalwart:v1.2.0` in `compose.yaml`;
`stalwart.image.tag` in the Helm values), so nothing changes under you on a restart. To upgrade:

1. Read the release notes between your version and the new one
   (<https://github.com/stalwartlabs/stalwart/releases>), especially for a new minor or major
   version, which may migrate the data store.
2. Back up both volumes (`stalwart-config` → `/etc/stalwart`, `stalwart-data` →
   `/var/lib/stalwart`), e.g. `docker run --rm -v artcraft-cloud_stalwart-data:/d -v "$PWD":/b alpine
   tar czf /b/stalwart-data.tgz -C /d .` with Stalwart stopped.
3. Change the tag: `STALWART_TAG=v1.x.y` in `.env` (compose) or `--set stalwart.image.tag=v1.x.y`
   (Helm).
4. `docker compose --profile mail pull stalwart && docker compose --profile mail up -d stalwart`
   (Helm: `helm upgrade`).
5. In artcraftCloud, **Mail › Test connection**, then open MailCraft once.

Earlier versions of `compose.yaml` mounted the volume at `/opt/stalwart`, which Stalwart 1.x does
not use: its configuration and data lived in the container and were lost when it was recreated.
The file now mounts `/etc/stalwart` and `/var/lib/stalwart`. If you ran the old file, export what you
need from Stalwart before recreating the container, or copy `/etc/stalwart` and `/var/lib/stalwart`
out of the running container (`docker cp`) into the new volumes.

## API

| Call | Who | What |
|---|---|---|
| `GET/PUT/DELETE /api/mail/config` | super admin | base URL, `auth` (`bearer`/`basic`), user name, `secret` (write only; empty keeps it), `create_api_key`, `public_host` |
| `POST /api/mail/test` | super admin | `{ok, message, edition, can_manage}` |
| `GET /api/mail/setup` | super admin | whether mail can be added here (`helper`: `host`, `outdated`, `kubernetes`, `manual`), the domain and whether it is an own domain, the stored choice, and the state of the last try (`idle`, `queued`, `running`, `done`, `failed`) with the host's message |
| `POST /api/mail/setup` | super admin | stores mail as on and asks the host to set it up; `409` without an own domain, without the host helper, while it runs, or when mail is already connected |
| `DELETE /api/mail/setup` | super admin | turns mail off: with the host helper, asks the host to stop the mail server (`202`); otherwise forgets the connection and stores mail as off (`200`); `409` while a run is going |
| `GET /api/mail/setup/log` | super admin | `{log}`: the log excerpt of the last failed run, for **View details** |
| `GET /api/mail/domains` | admins | domains; with DNS records for the super admin |
| `POST /api/mail/domains` | super admin | `{name}` |
| `GET /api/users/{id}/mail` | admins | `{email, mailbox, configured, domain_served, password_sync, sync_error}` |
| `PUT /api/users/{id}/email` | admins | `{email, create_mailbox}` |
| `DELETE /api/users/{id}/mailbox` | admins | `{delete, confirm}` |
| `GET /api/mail/me` | everyone | their own address, mailbox, `password_sync`, and `client` (host, user name, ports) |
| `POST /api/me/password`, `POST /api/users/{id}/password` | the person / admins | `{mail: none\|synced\|failed, error}` |
| `POST /api/mail/token` | everyone with a mailbox | `{token, expiresIn}` for the proxy |
| `/jmap/…` | bearer token | the JMAP proxy |

Admins follow the same rules as elsewhere: only the super admin touches another admin's account.

## Testing against a real Stalwart

```sh
podman run -d --name acc-stalwart -p 127.0.0.1:8091:8080 -p 127.0.0.1:9993:993 \
  -v acc-stalwart-etc:/etc/stalwart -v acc-stalwart-data:/var/lib/stalwart docker.io/stalwartlabs/stalwart:v1.2.0
podman logs acc-stalwart          # the bootstrap admin; finish setup at http://127.0.0.1:8091/admin
cd tests/e2e && MAIL_URL=http://127.0.0.1:8091 MAIL_ADMIN=admin@example.test MAIL_PASS=… node mail.js
# a mailbox signs in over IMAP with the artcraftCloud password:
curl -sk --url imaps://127.0.0.1:9993/INBOX --user 'ada@example.test:<password>' -X 'EXAMINE INBOX'
```

`tests/e2e/mail.js` connects the server (making an API key from the admin login), checks the DNS
records, creates a person with a mailbox, changes a password, and opens MailCraft on the inbox
through the proxy; with `IMAP_URL` set it also checks IMAP with the old and the new password. The
Rust tests (`cargo test -p artcraft-cloud-server mail`) run the same API against a stand-in Stalwart.
