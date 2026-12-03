# Kamori security and privacy, in plain language

Status: MVP user contract

[Русская версия](security-and-privacy.ru.md)

## The promise

Kamori encrypts calendar events, tasks, contacts, and attachments on your
device before they are uploaded. The hosted service stores ciphertext and the
signed operation envelopes needed to synchronize it. A server that follows the
protocol does not receive the content keys required to read that material.
Protection from a malicious server is not complete yet; see
[the current limitation](#current-limitation-who-keys-are-encrypted-for).

This is end-to-end encryption, not anonymity. The service must still know that
an account exists, which opaque spaces and devices belong to it, when encrypted
operations arrive, their padded size, and how much storage or traffic is used.
Network providers can also see that a device connects to Kamori. Titles,
descriptions, contact fields, DAV resource types, and plaintext attachment
names are not intentionally exposed to the service.

## Passwords, devices, and keys

Password authentication uses OPAQUE. The server verifies a login without
storing a password-equivalent database entry that can be used for an offline
guessing attack in the same way as a conventional password hash.

Web passkeys are optional and managed from Security settings. The browser—not
Kamori—offers the available password manager, device, phone, or physical-key
providers. Passkey names are encrypted locally with the account master key
before upload. Adding or deleting a passkey requires a fresh password check
and current TOTP when enabled; names can be changed locally at any time. A user
may remove the final passkey because the independent OPAQUE password login
remains available. Removing a passkey does not revoke already active sessions;
those are managed separately in the session list.

Every approved device has its own signing and encryption keys. Its signature
lets other clients reject operations that were not admitted from an authorized
writer, as long as the server reports the correct device keys. Removing a device
prevents future writes and future key delivery; it cannot erase plaintext that
the device already saw.

After a successful sign-in, a short-lived enrollment grant is bound to one exact
device request. The server enforces that it cannot be reused to substitute
different device keys. The new device obtains current space keys only by
decrypting account-recovery packages locally; a server that follows the protocol
never turns authentication into plaintext-key access.

The web vault encrypts keys and offline content in IndexedDB; account lookup
keys are pseudonymous hashes rather than usernames. Local browser unlock is
off by default and requires explicit consent. Its non-exportable WebCrypto key
protects copied storage, but does not make a hardware-binding claim: any code
executing under that origin in the browser profile can request decryption. Desktop and
mobile caches use SQLCipher, with the database key protected by the operating
system. These controls reduce exposure from copied application files, but they
cannot protect an unlocked device that is already controlled by malware or an
attacker.

## Current limitation: who keys are encrypted for

Clients encrypt space keys for your other devices and for members using public
keys supplied by the Kamori server. When a browser approves a desktop sign-in,
it encrypts the account master key for a key that also comes from the server.
Clients cannot yet check on their own that these keys belong to the devices and
people you expect.

Someone who only copies the server's database or stored files still gets
ciphertext. A malicious or taken-over server could do more: name its own key as
a recipient and read the data that key unlocks. Clients also cannot yet prove
that the server has shown them the complete history.

A new protocol that closes this gap is planned. Until it ships, do not rely on
Kamori to protect content from an attacker who controls the server.

## Recovery is your responsibility

Registration creates a 24-word data recovery kit. Store it offline, separately
from the device and password manager used for daily access. Kamori support
cannot reconstruct it and cannot decrypt your data without it.

During registration the web app can download a plaintext file named
`kamori-recovery-<random>.txt`. The browser creates it locally; its contents and
filename are never sent to Kamori. The file is a convenience copy, not
encrypted storage: move it out of Downloads into a password manager, encrypted
drive, or offline backup, and never share it.

Recovery replaces the password record, disables TOTP, revokes existing
sessions, passkeys, and devices, and creates a clean device identity. The kit
derives a separate recovery encryption identity; a current HPKE-wrapped copy of
each space key makes the data readable again. If the kit and every approved
device are lost, encrypted data is intentionally unrecoverable.

TOTP backup codes are different: they help complete a normal sign-in but do not
contain data keys and cannot replace the 24-word recovery kit.

## Sharing

Sharing uses a single-use code that expires after a user-selected period from
15 minutes to 7 days. The owner first rotates the space key and checkpoints
current state, so the code delivers the new key, current state, and a
reader/editor role—not earlier epoch history. A reader can decrypt and copy
content; “read only” means the server will not accept that member's writes, not
that plaintext can be made impossible to copy.

Removing a member rotates the key for future operations. It does not make
previously decrypted information disappear from that person's devices or
backups.

## Optional plaintext projections

Kamori's own clients keep the canonical data inside the encrypted model. Two
optional adapters deliberately cross that boundary:

- the desktop DAV bridge decrypts into a local SQLCipher cache and lets a
  chosen calendar or contacts application access it through authenticated
  loopback DAV;
- Android/iOS system projection writes selected decrypted copies to the
  operating system's Calendar or Contacts database after explicit permission.

On iOS, Kamori does not yet choose where the system calendar is created. If
iCloud calendars are active, the Kamori calendar is currently created in iCloud,
and Apple stores the copied events. Contact copies go to the phone's default
contacts account, which can also be iCloud. Leave calendar and contacts
integration off if you do not want this.

Those external applications or system stores may create plaintext indexes,
backups, notifications, or cloud copies under their own policies. Leave the
adapter disabled for the strongest isolation. Mobile never runs a localhost
DAV server.

## Telemetry and operations

Product telemetry, crash reporting, and marketing consent are separate and off
until the user explicitly enables each category. Essential server metrics are
limited to aggregate operational counters and do not include content, keys,
tokens, usernames, or per-space labels.

Quotas and emergency traffic breakers can reject new blob transfers while
authentication, encrypted operation sync, recovery, deletion, and
administration stay available. Kamori does not silently turn off the whole
service to control a bandwidth bill.

## What Kamori does not claim

- no protection yet from a malicious or compromised Kamori server;
- no anonymity or traffic-analysis resistance;
- no protection from a compromised, unlocked endpoint;
- no retroactive erasure from former members;
- no completed independent security audit until one is actually commissioned;
- no compatibility guarantee for an untested DAV client;
- no recovery bypass held by the operator.

Security issues should be reported through the private process in
`SECURITY.md`, never through a public issue containing exploit details.
