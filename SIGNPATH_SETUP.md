# SignPath setup (maintainer notes)

How to finish enabling SignPath Foundation code signing for this fork.
Until every step below is done, releases stay unsigned: the signing steps
in `.github/workflows/release.yml` only run when the repository variable
`SIGNPATH_ORGANIZATION_ID` is set.

## 1. Apply

- Eligibility terms: https://signpath.org/terms
- Application: fill in `OSSRequestForm` from https://signpath.org/apply
  and email it to oss-support@signpath.org from the maintainer's address.
- All team members must use MFA on GitHub and SignPath.

## 2. Configure SignPath (after approval)

- Project slug: choose one (e.g. `muselink`) and use it consistently.
- Trusted build system: GitHub Actions, linked to `liru55/MuseLink`,
  workflow `.github/workflows/release.yml`.
- Signing policy slug: `release-signing` (manual approval by the
  approver for every release).
- Artifact configurations:
  - `windows-installer`: a single PE file (`*-setup.exe`) with
    Authenticode signing; file metadata restrictions must set the
    product name to `MuseLink` and require a consistent product version.
  - `windows-portable`: a ZIP file containing `muse-connector.exe` with
    Authenticode signing for the PE file inside; same metadata rules.
- Create a CI user with submitter permission and generate its API token.

## 3. Configure GitHub (liru55/MuseLink)

Secrets (Settings → Secrets and variables → Actions → Secrets):

- `SIGNPATH_API_TOKEN`: the CI user's API token.

Variables (same page → Variables):

- `SIGNPATH_ORGANIZATION_ID`: the SignPath organization ID (GUID).
  Setting this variable is the switch that enables signing.
- `SIGNPATH_PROJECT_SLUG`: the project slug from step 2.

## 4. Release flow once enabled

Pushing a `v*` tag builds as before, then submits the installer and the
portable zip to SignPath. The run waits (`wait-for-completion`) until an
approver approves the signing request in SignPath. The signed files
replace the unsigned ones before `SHA256SUMS.txt` is generated, so the
published hashes always match the signed files.
