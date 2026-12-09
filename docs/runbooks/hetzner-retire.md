# Retiring the Hetzner deployment

This runbook removes everything Kamori has on Hetzner through the Pulumi stack
`production`, then revokes the credentials that are no longer needed. The owner
runs every command in their own Fish shell, with the local Pulumi CLI, against
the same B2 state backend that GitHub Actions uses. No infrastructure workflow
runs.

What goes:

- 9 hcloud resources: the network `kamori-beta` and its subnet, the placement
  group, 3 firewalls, the 100 GB volume `kamori-beta-db-primary-data` with the
  PostgreSQL data, the DNS zone `kamori.app`, and the managed certificate
  `kamori-beta-public`.
- The Hetzner Object Storage bucket `kamori-app-production-dr` and its objects.
- The 12 Porkbun NS records that delegate `_acme-challenge{,.app,.api,.admin}`
  to the Hetzner zone.
- The providers `hetzner`, `hetzner-object-storage` and `porkbun`.
- Afterwards, by hand: the Hetzner project (with its API token, S3 credentials
  and SSH key), the Porkbun API key, three dormant B2 keys, and the GitHub
  variable `BETA_OPS_HOST`.

What stays:

- The B2 buckets `kamori-production-primary`, `kamori-production-postgres` and
  `kamori-production-pulumi-state`, and the B2 key of the state bucket.
- The domain `kamori.app` at Porkbun.
- In the stack: the 3 `random` passwords and the 18 `tls` resources, with
  unchanged names. `pgbackrest-cipher-pass` decrypts the PostgreSQL backups in
  B2; if it were deleted, those backups could not be decrypted.

The PostgreSQL data on the volume and the DR copy are lost. This is accepted
(`docs/CAVEATS.md`, C62).

The order matters. The NS records must be deleted in the same update as the
zone, and before it. If they outlived the zone, anyone who creates the zone
`kamori.app` in their own Hetzner account would answer the ACME challenges and
could get trusted certificates for `kamori.app` and its subdomains. The CAA
records added in step 1 block issuance while resolvers still cache the old
delegation (TTL 600 s) and for as long as Kamori is dormant.

Every step ends with what means **go** and what means **stop**. On a stop,
change nothing else and bring the output to review.

## Before you start

- The pull request `infra/retire-hetzner` is reviewed and its CI is green. It
  commits `deploymentMode: retired`. Run every step from that branch, before
  the merge, so a fix found in a preview lands in the same PR.
- Nobody dispatches `Hosted infrastructure` or `Deploy cloud server` until
  step 9 disables them.
- Tools: Pulumi CLI `3.259.0` (pinned in `infra/Pulumi.yaml`), Go from
  `infra/go.mod`, `jq`, `dig`, `gh`.
- Keep the three preview summaries (step 2, step 3 and step 5) for the PR.

Open a new Fish shell. Load the backend credentials and the passphrase as in
`SECRETS.md` §1. `set -gx` keeps them in this shell only; `read -s` keeps the
secrets out of the history. Never use `set -U` or `set -Ux`: universal
variables are stored unencrypted on disk.

```fish
set -gx PATH ~/.pulumi/bin $PATH
pulumi version          # go: v3.259.0
set -gx AWS_ACCESS_KEY_ID 'YOUR_PULUMI_BUCKET_KEY_ID'
read -gx -s -P 'B2 Pulumi application key: ' AWS_SECRET_ACCESS_KEY
echo
read -gx -s -P 'Pulumi config passphrase: ' PULUMI_CONFIG_PASSPHRASE
echo
set -gx AWS_REGION eu-central-003
set -gx AWS_REQUEST_CHECKSUM_CALCULATION when_required
set -gx AWS_RESPONSE_CHECKSUM_VALIDATION when_required
```

`YOUR_PULUMI_BUCKET_KEY_ID` is the keyID of the B2 key restricted to
`kamori-production-pulumi-state` (the same value as the GitHub secret
`B2_PULUMI_KEY_ID`). It is an identifier, not a secret.

From the repository root:

```fish
git switch infra/retire-hetzner
git pull --ff-only
git status --short      # go: no output
cd infra
pulumi login 's3://kamori-production-pulumi-state?endpoint=s3.eu-central-003.backblazeb2.com&region=eu-central-003&awssdk=v2&s3ForcePathStyle=true'
pulumi stack select production
pulumi whoami --verbose
pulumi config get kamori:deploymentMode         # go: retired
pulumi config get kamori:hostProvisioningPhase  # go: retire
pulumi stack output publicDNSNameservers        # write down the three Hetzner nameservers
```

**Go:** CLI `v3.259.0`, the backend URL above, stack `production`, mode
`retired`. **Stop:** another CLI version, a login or passphrase error, or a
different mode.

All later commands run in `infra` in this shell.

Before anything changes, keep a local copy of the state. The value of
`pgbackrest-cipher-pass`, which decrypts the PostgreSQL backups in B2, exists
only in the Pulumi state, and this run rewrites that state several times.
Secrets in the file stay encrypted with the passphrase.

```fish
pulumi stack export --file pulumi-production-2026-12-09-backup.json
test -s pulumi-production-2026-12-09-backup.json; and echo non-empty
git check-ignore -v pulumi-production-2026-12-09-backup.json
git status --short
```

**Go:** `non-empty`; `git check-ignore` names the `.gitignore` rule
`infra/pulumi-*-backup.json`; `git status --short` prints nothing. Keep the
file outside the repository afterwards, next to the offline recovery record.
**Stop:** an export error, an empty file, or the file shown by `git status`.

## 1. CAA records at Porkbun and a baseline of the delegation

In Porkbun: **Domain Management → kamori.app → DNS**. Add two records for the
apex (host left empty), TTL 600:

| Type | Host | Answer |
|---|---|---|
| CAA | (empty) | `0 issue ";"` |
| CAA | (empty) | `0 issuewild ";"` |

If the form has separate fields, use flag `0`, tag `issue` (or `issuewild`)
and value `;`.

While you are in the record list:

- Delete Porkbun's default parking records, if present: an `ALIAS` at the
  apex or a `*` `CNAME` to `pixie.porkbun.com`. The passkey scope is
  `kamori.app`, so every host under it matters.
- Expected besides the CAA records: the 12 `NS` records under
  `_acme-challenge`, `_acme-challenge.app`, `_acme-challenge.api` and
  `_acme-challenge.admin` (Pulumi deletes them in step 5), and mail records if
  you use the domain for mail. **Stop** if any `A`, `AAAA`, `CNAME` or `NS`
  record other than those 12 points at a Hetzner name or address.

Find Porkbun's nameservers for `kamori.app` and check the CAA records on each
of them:

```fish
set -g porkbun_ns (dig +short NS kamori.app @1.1.1.1)
printf '%s\n' $porkbun_ns
for ns in $porkbun_ns
    echo "== $ns"
    dig +norecurse +noall +answer CAA kamori.app @$ns
end
```

**Go:** every nameserver ends in `.ns.porkbun.com.`, and each one answers
exactly `0 issue ";"` and `0 issuewild ";"`. **Stop:** a nameserver that is
not Porkbun's, a missing CAA record, or any other CAA record. A new record may
take a minute to reach every Porkbun nameserver; repeat before stopping.

Define the delegation check for this shell and run it once as a baseline. It
asks Porkbun's own nameservers without recursion. A recursive resolver would
print nothing both when the delegation is gone and when it still points at a
deleted zone, so it cannot tell the safe case from the dangerous one.

```fish
function acme_delegation_check
    for name in _acme-challenge _acme-challenge.app _acme-challenge.api _acme-challenge.admin
        for ns in $porkbun_ns
            set -l out (dig +norecurse +time=5 +tries=2 NS $name.kamori.app @$ns)
            set -l code (string match -r 'status: [A-Z]+' -- $out)
            if string match -qi '*hetzner*' -- $out
                echo "DELEGATED  $name.kamori.app @ $ns ($code)"
            else if string match -qr 'status: (NOERROR|NXDOMAIN)' -- $out
                echo "clear      $name.kamori.app @ $ns ($code)"
            else
                echo "NO ANSWER  $name.kamori.app @ $ns ($code)"
            end
        end
    end
end
acme_delegation_check
```

**Go (baseline):** every line says `DELEGATED`. This proves the check sees a
delegation. **Stop:** any `NO ANSWER`, or `clear` while the Porkbun UI still
lists the NS records.

## 2. Step 0: preview in `paused` (no change expected)

The Go SDK and providers moved since the last production preview (October
2026): hcloud 1.41.0 → 1.43.4, random 4.21.1 → 4.21.6, tls 5.5.1 → 5.6.3, the
Pulumi SDK 3.259.0 → 3.272.0. This preview, with the mode the stack has now,
shows whether that alone changes anything. It also proves that moving the
generated passwords and PKI out of the host code kept their URNs.

```fish
pulumi config set kamori:deploymentMode paused
git diff --stat         # go: only Pulumi.production.yaml changed
pulumi preview --diff --refresh
```

**Go:**
- `Resources: 47 unchanged`, or
- `1 to update, 46 unchanged`, where the update is
  `pulumi:providers:hcloud hetzner` and its only diff is `version`
  (`"1.41.0" => "1.43.4"`).

Acceptable drift that the refresh may show without counting it:
- `dr-blobs` `[diff: -forceDestroy]` (the refresh always drops it)
- output-only changes on `public-tls-certificate` if Hetzner renewed it

`pulumi config set` may reformat the stack file, so `git diff --stat` can
show more than one changed line; step 5 restores the committed file either
way.

Write down how many updates this preview showed. That is `N0`: 0 or 1.

**Stop:**
- any create, delete or replace
- any update other than the `hetzner` provider's `version`
- any update or replace of a `random:` or `tls:` resource
- an error saying the program needs a newer Pulumi CLI

## 3. Step A: `retiring` (lifts every protection, deletes nothing)

```fish
pulumi config set kamori:deploymentMode retiring
pulumi preview --diff --refresh
```

**Go:** `4 + N0` to update, `43 - N0` unchanged, 0 create, 0 delete,
0 replace. So `4 to update, 43 unchanged` if step 0 showed no change, or
`5 to update, 42 unchanged` if it showed the provider version. The updates:

| Resource | Change |
|---|---|
| `hcloud:index:Volume db-primary-data` | `deleteProtection: true => false` |
| `hcloud:index:Network private-network` | `deleteProtection: true => false` |
| `hcloud:index:Zone certificate-dns-zone` | `deleteProtection: true => false` |
| `minio:index:S3Bucket dr-blobs` | `forceDestroy` becomes `true` |
| `pulumi:providers:hcloud hetzner` (only if `N0` = 1) | `version` |

The step also removes Pulumi `protect` from the zone, the certificate, the
bucket, the volume and the 12 NS records, and `retainOnDelete` from the volume.
Those option changes are not counted in the summary, and the preview may not
show them; the export check below verifies them.

**Stop:** any create, delete or replace, a different count, or any other
update.

Apply it:

```fish
pulumi up --diff --refresh
```

Answer `yes` only if the plan matches the preview. **Go:** the run ends with
the same counts (`~ 4 updated` or `~ 5 updated`). **Stop:** an error; nothing
has been deleted, so rerun the same `up` once and stop if it fails again.

Check, read-only, that the options reached the state:

```fish
pulumi stack export | jq -r '.deployment.resources[] | select(.protect == true or .retainOnDelete == true) | .urn'
pulumi stack export | jq '[.deployment.resources[] | select(.type == "hcloud:index/volume:Volume" or .type == "hcloud:index/network:Network" or .type == "hcloud:index/zone:Zone") | {type, deleteProtection: .outputs.deleteProtection}]'
pulumi stack export | jq '.deployment.resources[] | select(.type == "minio:index/s3Bucket:S3Bucket") | {forceDestroy: .outputs.forceDestroy, objectLocking: .outputs.objectLocking}'
```

**Go:** the first command prints nothing. The second shows
`deleteProtection: false` for all three. The third shows `forceDestroy: true`
and `objectLocking` false or null. **Stop:** any URN from the first command, any
`true` in the second, or `forceDestroy` not `true`. Do not start step B.

Rollback at this point is complete: `pulumi config set kamori:deploymentMode
paused`, preview (the same updates in reverse), `up`. Nothing has been deleted.

## 4. The DR bucket

In the Hetzner Console, open the project, then **Object Storage →
`kamori-app-production-dr`**. Note the object count and size for the PR.

- Check that **Object Lock** is disabled. The code never enabled it; it can
  only have been set when the bucket was created.
- Check that versioning is not enabled, if the Console shows it.

**Go:** Object Lock disabled. **Stop:** Object Lock enabled with retention on
objects. Hetzner cannot delete locked objects before the retention ends, and
the teardown needs a new date.

Do not empty the bucket by hand. Step B deletes it with its objects through
`forceDestroy`, which the state recorded in step A. That is why step B runs
with `--refresh=false`: a refresh would drop `forceDestroy` from the state.

## 5. Step B: `retired` (deletes the Hetzner resources)

Restore the committed stack file:

```fish
git checkout -- Pulumi.production.yaml
git status --short                      # go: no output
pulumi config get kamori:deploymentMode # go: retired
```

Step B cannot be undone and runs with `--refresh=false`, so it trusts the
state completely. Repeat two of the export checks from step 3 now, also when
you resume a session later:

```fish
pulumi stack export | jq -r '.deployment.resources[] | select(.protect == true or .retainOnDelete == true) | .urn'
pulumi stack export | jq '.deployment.resources[] | select(.type == "minio:index/s3Bucket:S3Bucket") | {forceDestroy: .outputs.forceDestroy, objectLocking: .outputs.objectLocking}'
```

**Go:** the first prints nothing; the second shows `forceDestroy: true`.
**Stop:** any URN, or `forceDestroy` not `true`. Go back to step 3.

Preview with the state exactly as step A wrote it, and keep a log:

```fish
set -g step_b_log (mktemp)
pulumi preview --refresh=false --non-interactive 2>&1 | tee $step_b_log
grep -ci retain $step_b_log
grep -nE 'public-tls-certificate|acme-delegation-|certificate-dns-zone|private-subnet|private-network' $step_b_log
```

**Go:**
- The summary is `25 to delete, 22 unchanged`; 0 create, 0 update, 0 replace.
- The 25 deletes:
  - the 9 hcloud resources: `public-tls-certificate`,
    `certificate-dns-zone`, `db-primary-data`, `private-subnet`,
    `private-network`, `app-placement`, `app-firewall`, `database-firewall`,
    `ops-firewall`
  - `dr-blobs`
  - the 12 `acme-delegation-{apex,app,api,admin}-{1,2,3}`
  - the providers `hetzner`, `hetzner-object-storage` and `porkbun`
- The 22 unchanged are the stack, the 3 `random` passwords (with
  `pgbackrest-cipher-pass`) and the 18 `tls` resources.
- `grep -ci retain` prints `0`. This grep is only a weak signal: the exact
  marker text of CLI 3.259 for a retained delete is not confirmed. The real
  guards against a volume that leaves the state but stays billed are the
  export check above (no `retainOnDelete`) and the empty Volumes list in
  step 7.
- In the `grep -n` listing, `public-tls-certificate` comes before every
  `acme-delegation-*`, every `acme-delegation-*` before
  `certificate-dns-zone`, and `private-subnet` before `private-network`.

**Stop:**
- any line with `retain`: the volume would only leave the state and Hetzner
  would keep billing it
- `certificate-dns-zone` listed before any `acme-delegation-*` record
- any create, update or replace
- any `random:` or `tls:` resource that is not unchanged
- a different number of deletes

For a closer look at single resources, `pulumi preview --diff --refresh=false`
shows the same plan with properties.

Apply it:

```fish
pulumi up --diff --refresh=false
```

Answer `yes` only if the plan matches the preview. **Go:** the run ends with
`- 25 deleted, 22 unchanged`. Deleting the bucket's objects can take a few
minutes.

If it fails part-way, Pulumi keeps the zone until every NS record is deleted:
a record delete that fails at Porkbun stops the zone delete. Do not delete
anything in the Hetzner Console, through `hcloud`, or with
`pulumi destroy --target`.
- **BucketNotEmpty:** empty the bucket in the Hetzner Console's object browser,
  or with an S3 client and the Hetzner S3 pair in a separate shell that has
  none of this shell's `AWS_*` variables. Use only the endpoint
  `https://fsn1.your-objectstorage.com` and the bucket
  `kamori-app-production-dr`. Then rerun the preview and the `up`
  above.
- **Any other error:** run the preview above again. It should show only the
  remaining deletes. Then rerun the same `up`, once. **Stop** if it fails
  again, or if a preview warns about pending operations.

Final preview, with a refresh:

```fish
pulumi preview --diff --refresh
```

**Go:** `Resources: 22 unchanged`, no changes. **Stop:** anything else.

## 6. DNS check against Porkbun's nameservers

```fish
acme_delegation_check
for ns in $porkbun_ns
    echo "== $ns"
    dig +norecurse +noall +answer CAA kamori.app @$ns
end
```

**Go:** every delegation line says `clear`. The answer has no `hetzner` name,
and the authority section holds only the `kamori.app` SOA of Porkbun. Both CAA
records are still there. In the Porkbun UI, no `NS` record is left under
`_acme-challenge*`. The record list holds the 2 CAA records, plus mail records
if you have them.

**Stop:**
- any `DELEGATED` line: look at the Porkbun UI first. If the NS record is
  still listed, delete it at once, then find out why Pulumi did not. If it is
  not listed, Porkbun's nameservers may still serve the deleted record for a
  short time: repeat `acme_delegation_check` after a minute, and stop only if
  `DELEGATED` persists
- `NO ANSWER`: repeat; if it persists, query another of `$porkbun_ns`
- a CAA record missing

Recursive resolvers may keep the old delegation for up to 600 s; the CAA
records cover that window.

## 7. Hetzner Console: nothing left

In the project, every list is empty:
- Servers
- Volumes
- Load Balancers
- Networks
- Firewalls
- Placement Groups
- Primary IPs
- Floating IPs
- Snapshots and Backups (Images)
- Certificates
- DNS zones
- Object Storage buckets

Also check the following:
- Filter by label `service=kamori` in `nbg1`, `fsn1` and `hel1`.
- The legacy DNS Console (`dns.hetzner.com`) has no zone.
- At account level, outside the project, there are no Storage Boxes and no
  Robot products for Kamori.

**Go:** all empty; the SSH key `operator-key-main` and the API token and S3
credentials may remain until step 10. **Stop:** anything else is listed.
Delete it only after review: the project delete in step 10 would refuse
anyway.

## 8. Record the result in the PR

Add to the PR:
- the commit SHA you ran
- the summaries of step 0, step A and step B
- the final `22 unchanged`
- the DR bucket's object count

**Go:** the PR holds all four. **Stop:** none; this step only records.

## 9. GitHub: disable the workflows, merge, protect `production`

From now on a run from a branch that still says `paused` would try to create
everything again. Disable both workflows first:

```fish
gh workflow disable "Hosted infrastructure"
gh workflow disable "Deploy cloud server"
gh workflow list --all | grep -E 'Hosted infrastructure|Deploy cloud server'
```

**Go:** both show `disabled_manually`. **Stop:** either still shows `active`;
do not merge until both are disabled.

Merge the PR in the web UI. Then check that `main` carries `retired`:

```fish
git fetch origin
git show origin/main:infra/Pulumi.production.yaml | grep deploymentMode   # go: kamori:deploymentMode: retired
```

**Stop:** `main` shows any other mode. Do not delete the Hetzner project
until `main` says `retired`.

Protect the `production` Environment. In the web UI, open **Settings →
Environments → production**:

1. Under **Deployment protection rules**, tick **Required reviewers** and add
   yourself. Leave **Prevent self-review** off: as the only maintainer you
   would otherwise never be able to approve a run.
2. Under **Deployment branches and tags**, choose **Selected branches and
   tags** and add the branch rule `main`.
3. Save.

Check it, read-only. Quote the paths: Fish would expand the braces otherwise.

```fish
gh api 'repos/{owner}/{repo}/environments/production' --jq '{deployment_branch_policy, protection_rules}'
gh api 'repos/{owner}/{repo}/environments/production/deployment-branch-policies' --jq '.branch_policies[] | {name, type}'
```

**Go:**
- `deployment_branch_policy` is `{"custom_branch_policies": true, "protected_branches": false}`.
- `protection_rules` holds a `required_reviewers` rule that names you.
- The only branch policy is `{"name": "main", "type": "branch"}`.

**Stop:** `deployment_branch_policy` is null or a rule is missing.

The `release` Environment of `release-clients.yml` is not affected.

## 10. Delete the Hetzner project

Only now, after the final preview and the merge. In the Hetzner Console, open
the project's settings and delete the project. This removes the project's
token, its S3 credentials and the SSH key `operator-key-main` at once. Hetzner
refuses while the project holds billable resources, which is a last check
that nothing is left.

**Go:** the project is gone from the project list. **Stop:** Hetzner refuses;
go back to step 7.

## 11. Revoke the Porkbun API key

In Porkbun, open **Account → API Access** and delete the key that Pulumi used
(for example `kamori-production-pulumi`; `SECRETS.md` §3). Then, under
**Domain Management → kamori.app → Details**, switch **API Access** off for
the domain, unless something else uses it.

**Go:** the key is no longer listed. The retired program reads no Porkbun key.
**Stop:** the key is still listed after the delete. Step 14 checks that
nothing still needs it.

## 12. Revoke the three dormant B2 keys

In Backblaze, open **Application Keys**. Delete exactly these three:

| keyName | Bucket | Access | Former consumer |
|---|---|---|---|
| `kamori-production` | `kamori-production-primary` | Read and Write | the API (`b2RuntimeKeyId`) |
| `kamori-production-postgres` | `kamori-production-postgres` | Read and Write | pgBackRest (`postgresBackupKeyId`) |
| `kamori-production-replication` | `kamori-production-primary` | Read Only | the DR replication (`b2ReplicationKeyId`) |

Before each delete, compare the key's bucket with the table.

**Stop:** a key whose bucket is `kamori-production-pulumi-state`, or whose
keyID equals `echo $AWS_ACCESS_KEY_ID`. That is the state key, and it stays.
Deleting it locks Pulumi and GitHub out of the state.

A later pgBackRest restore needs a new key for `kamori-production-postgres`.
Create it at that point.

## 13. Delete `BETA_OPS_HOST`

The ops IPv4 was released in October 2026 and may now belong to someone else.

```fish
gh variable delete BETA_OPS_HOST --env production
gh variable list --env production
```

**Go:** `BETA_OPS_HOST` is gone; `BETA_APP_ONE_HOST`, `BETA_APP_TWO_HOST` and
`BETA_SSH_HOST_CA_PUBLIC_KEY` remain. **Stop:** `BETA_OPS_HOST` is still
listed, or one of the other three is missing.

## 14. Last preview and end of session

This preview needs only the B2 state key and the passphrase. It shows that
none of the revoked credentials is still needed.

```fish
git switch main
git pull --ff-only
pulumi config get kamori:deploymentMode   # go: retired
pulumi preview --diff --refresh           # go: 22 unchanged
set -e AWS_SECRET_ACCESS_KEY PULUMI_CONFIG_PASSPHRASE AWS_ACCESS_KEY_ID
functions -e acme_delegation_check
rm $step_b_log
```

**Go:** mode `retired` and `Resources: 22 unchanged`. **Stop:** any change,
or an error about a missing config value or a credential. Either would mean
the retired program still reads something that was revoked; bring the output
to review.

Then close the shell.

Previews from about 2027-08-21 on show 3 `tls` replacements: the PostgreSQL
leaf certificates enter early renewal 30 days before they expire. That is
expected and harmless: no host uses them while the stack is retired.

## Revival

1. Before any certificate is requested:
   - Search a certificate transparency log for `kamori.app`, for example
     `crt.sh`. Check that every certificate still valid is one Hetzner
     requested.
   - At Porkbun, replace `kamori.app CAA 0 issue ";"` with
     `0 issue "letsencrypt.org"`, the CA behind Hetzner managed certificates.
     Keep `0 issuewild ";"`: Kamori requests no wildcard. Check it on every
     Porkbun nameserver as in step 1.
   - Without this change the managed certificate fails with no clear cause.
2. Create new provider credentials:
   - A new Hetzner project with a Read & Write API token:
     `pulumi config set --secret kamori:hcloudToken`.
   - An Object Storage S3 pair: `kamori:hetznerObjectAccessKey` and
     `kamori:hetznerObjectSecretKey`.
   - The SSH key `operator-key-main`, or update `kamori:sshKeys`.
3. Create a new Porkbun API key restricted to `kamori.app` and switch API
   access on for the domain: `kamori:porkbunApiKey` and
   `kamori:porkbunSecretApiKey` (`SECRETS.md` §3).
4. Create the three B2 keys again as `SECRETS.md` §3 describes. Store them in
   `b2RuntimeKeyId/ApplicationKey`, `postgresBackupKeyId/ApplicationKey` and
   `b2ReplicationKeyId/ApplicationKey`.
5. In a PR, set `deploymentMode: paused`, keeping
   `hostProvisioningPhase: retire`. Enable the workflow:
   `gh workflow enable "Hosted infrastructure"`. Expected preview: 25 creates
   (the 22 Hetzner and Porkbun resources with the same names, plus the 3
   providers) and 22 unchanged.
   - The new zone may get other nameservers; the NS records follow the zone.
   - If certificate issuance fails at first, wait 600 s (the DNS TTL) and
     rerun the same `up`.
   - The names `kamori-app-production-dr` and `kamori.app` may have been taken
     in another Hetzner account meanwhile. If so, the bucket needs a code
     change to its name, and the zone needs Hetzner support.
6. Resume as `infra/README.md` describes:
   - `deploymentMode: active` with `hostProvisioningPhase: replace`, then
     `protect`.
   - Then set `BETA_OPS_HOST` again from `pulumi stack output opsPublicIPv4`,
     and enable `Deploy cloud server`.
7. Decide in the revival PR what happens to the PostgreSQL data:
   - The cluster on the new volume is empty.
   - The pgBackRest repository in B2 still holds the old stanza, so a new
     `stanza-create` fails.
   - Either restore from B2 (possible because `pgbackrest-cipher-pass` was
     kept, with a new postgres-bucket key), or archive the old repository
     path first.

`retiring` plays no part in a revival. `paused` declares everything again.
