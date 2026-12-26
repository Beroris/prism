# Signing releases

Prism's Windows releases are **not signed yet**. Everything needed to sign them is in place and checked on every build, and waits for a certificate. The Mac app is signed with a certificate of its own, which is [further down](#on-the-mac). This page says what signing changes, how to turn it on, and which certificates are worth looking at.

## What it changes

Without a signature, Windows SmartScreen may stop the installer with "Windows protected your PC" until the person chooses More info, then Run anyway. The file is listed as coming from an unknown publisher.

A signature from a certificate Windows trusts does three things:

- Windows shows who published the file, and the prompts are milder.
- Windows can tell if the file was changed after it was signed.
- Prism's own updater starts holding updates to that publisher (see below).

It doesn't make the SmartScreen prompt go away at once. Microsoft [describes](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation) two things SmartScreen goes by: the reputation of the file itself, and the reputation of the publisher that signed it. An unsigned file has only the first, so every new version starts from nothing. A signed one lets reputation build on the certificate, which can spare later releases the warning. No kind of certificate skips the wait any more, the dearer "EV" kind included, and changing certificate starts the publisher's reputation again.

## How to sign a release

`scripts/package-windows.ps1` signs when it's told which certificate to use, as a parameter or in the environment:

| Parameter | Environment | What it is |
|---|---|---|
| `-SignThumbprint` | `PRISM_SIGN_THUMBPRINT` | A certificate in the Windows certificate store, by its SHA-1 thumbprint. This covers a certificate on a card or USB token, and cloud certificates that appear in the store while their app is signed in. |
| `-SignArgs` | `PRISM_SIGN_ARGS` | signtool arguments that pick the certificate some other way, for a signing service that plugs into signtool. |
| `-TimestampUrl` | `PRISM_TIMESTAMP_URL` | The timestamp server. Without one it's `http://timestamp.digicert.com`. A signing service may need its own. `none` leaves the timestamp off, which is only for tests. |

```
pwsh scripts/package-windows.ps1 -SignThumbprint 0123456789ABCDEF0123456789ABCDEF01234567
```

With a certificate, the script:

1. signs `prism.exe`, so the installed copy and the portable copy are both signed (they're the same file),
2. has Inno Setup sign the uninstaller and then the installer,
3. checks both files in `dist/`, and stops if a signature isn't one Windows accepts, if it has no timestamp, or if the two were signed in different names.

Every signature is SHA-256 with an RFC 3161 timestamp. The timestamp is what keeps a release valid after the certificate itself runs out.

With no certificate the script builds an unsigned release and says so. signtool comes with the Windows SDK: `winget install Microsoft.WindowsSDK.10.0.26100`.

The certificate and its key never go in this repository, and the build on GitHub doesn't have them.

## What the updater does with it

A downloaded update always has to match the size and SHA-256 its release lists on GitHub. Signing adds a second check, which doesn't go through GitHub at all:

| This copy of Prism | The update | What happens |
|---|---|---|
| Not signed | Not signed | Installed, on the checksum alone. |
| Not signed | Signed, and Windows accepts it | Installed. This is how an unsigned copy becomes a signed one. |
| Signed | Signed by the same publisher | Installed. |
| Signed | Signed by someone else, signed in the same name under another authority, or not signed | Not installed. |
| Signed, but this computer can't confirm it | Anything | Not installed. |
| Either | A signature that doesn't hold | Not installed. |

When an update is turned away as it comes down, Prism says why and points to the release page, and doesn't download that version again for as long as it keeps running and that version stays the newest. Each time Prism is started it looks afresh, so it says so once more then. One that's turned away only when you choose to install it is cleared away and fetched again, since the copy on disk may be what was wrong.

The row before last is a signed copy whose own signature doesn't check out where it's running: the file was changed, or the computer doesn't trust the certificate's authority and can't reach it. Such a copy doesn't update itself at all. Treating it as unsigned would let an unsigned update in. The same goes for a computer where Windows' signature checking isn't working at all, and reports nothing to check. Prism looks in the file itself for a signature, so a program that carries one is never taken for an unsigned one: either Windows vouches for it, or it doesn't hold.

So once people are on a signed release, getting into the GitHub account isn't enough by itself to push them an update: the update also has to carry a signature Windows accepts, from the same publisher. How much that adds depends on who else can sign under that publisher's name, which is the thing to weigh about Azure Artifact Signing and SignPath Foundation below.

Both checks are made on the file itself, twice: when it has come down, and again when you choose to install it, which can be days later. The second time, Prism opens the file so that nothing else can write to it, move it or delete it, checks its size, its SHA-256 and its signature through that one hold, and keeps the hold until Windows has started the file. So the file that was checked is the file that's started.

How far that reaches depends on the copy:

- **The portable copy:** all the way. The new exe is moved into place by the same hold and started from there, and that's the whole update.
- **The installed copy:** as far as starting Setup. Setup then reads the rest of itself from the same file, by name, after Prism has quit to be replaced, and nothing holds the file for it at that point. Swapping the file then would take something already running as you, which could as easily change Prism's own files.

### What "the same publisher" means

Two things, and both have to match:

- **The name the certificate was issued to**: its whole subject, such as `CN=…, O=…, C=…`, compared exactly.
- **The root authority that vouches for it**: the certificate at the top of the chain Windows followed, compared by its SHA-256.

The name alone wouldn't do. Anyone can ask some other authority for a certificate in a name like yours, and Windows would accept the result as a valid signature. With the authority pinned as well, an impostor would have to get the same authority to issue a certificate in your exact name.

The certificate's own key isn't part of it, on purpose. Certificates are renewed, and Azure Artifact Signing issues a fresh one every few days. Pinning the key would stop updates at each renewal.

How much the pair pins down depends on the authority. One that issues a given name to one holder only makes it exact. Azure Artifact Signing doesn't: see what's said about it below before choosing it.

### When the certificate changes

- **Renewed, or reissued, by the same authority in the same name**: nothing to do. Both parts match, and updates carry on.
- **A different name, or a different authority**: signed copies will not install that release by themselves. They say why and point to the release page, and people download it by hand that one time. After that they're on the new publisher and updates carry on. There's no way round this from inside Prism, and there isn't meant to be: a copy can't tell a real move from an impostor's. Say so in that release's notes.
- **The authority replaces its root certificate**: the same as a different authority, for the same reason. It's rare, and authorities announce it well ahead.

So choose a certificate, and an authority, you expect to stay with.

Two more things to know before the first signed release:

- **There's no going back to unsigned.** A signed copy refuses an unsigned update, so every release after the first signed one has to be signed.
- **None of this has met a real certificate yet.** It's tested with a certificate made for the test, and against other publishers' signed programs. The first signed release is the first real use.

Prism doesn't ask whether a certificate has been revoked. That would mean a call to the certificate's authority, which can hang an update on a slow connection and tells the authority that this computer is updating Prism. So a certificate revoked after signing isn't caught by this check. Windows may still fetch a missing link in the certificate's chain, as it does for any signed program: without that, a computer that hadn't yet met the authority's root would take a good signature for a bad one.

## Choosing a certificate

Prices and rules change. These are the three worth looking at for a free, open-source app, as they stood in November 2026. Check each one's own page before deciding. Microsoft keeps [its own comparison](https://learn.microsoft.com/windows/apps/package-and-deploy/code-signing-options).

- **[Azure Artifact Signing](https://azure.microsoft.com/products/artifact-signing)** (it used to be called Trusted Signing). About $10 a month. Microsoft checks who you are and issues short-lived certificates itself, so there's no key to keep safe. Microsoft's page lists it as open to individuals in the USA and Canada only, and to organizations there and in the EU and UK. It plugs into signtool, so it goes through `-SignArgs` with its `/dlib` and `/dmdf` arguments, and its own timestamp server, `http://timestamp.acs.microsoft.com`. One thing to settle first: all its certificates lead back to the same Microsoft root, whoever they're issued to, and an individual's is in their legal name, which someone else can share. So the name and the root together don't single you out. Microsoft [puts an identifier](https://learn.microsoft.com/azure/trusted-signing/concept-trusted-signing-cert-management) of the checked identity in each certificate for exactly this, and Prism doesn't read it yet. Its same-publisher rule would need to before the first release signed this way.
- **[SignPath Foundation](https://signpath.org/)**. Free for open-source projects. The certificate belongs to the foundation, so Windows shows "SignPath Foundation" as the publisher, not you. In return it has [conditions](https://signpath.org/terms): the release has to be built on GitHub from this public repository rather than on your own computer, each signing has to be approved, and the project has to publish a signing policy that credits them. Using it would mean adding a release job to the GitHub build. One thing follows from the shared name: every project the foundation signs for has the same publisher, so Prism's same-publisher rule would accept a file signed for any of them. What stands between the GitHub account and a signed update would then be the foundation's own rules, that it signs only what this repository's build produced and only once someone approves it, and no longer a key that only you hold.
- **[Certum Open Source Code Signing](https://shop.certum.eu/open-source-code-signing.html)**. Some tens of euros a year, issued to individuals. The key stays in their cloud or on a card, and the certificate appears in the Windows certificate store while their app is signed in, so it goes through `-SignThumbprint`.

An ordinary certificate from any other authority works the same way as Certum's, and Microsoft puts those at $150 to $300 a year.

A certificate issued to you as an individual carries your legal name, and everyone who downloads Prism can read it in the file's properties. SignPath Foundation's is the one that doesn't.

A certificate you make yourself doesn't help: Windows doesn't trust it, so nothing changes for the people downloading. It's only good for testing, which is what the build does.

## On the Mac

macOS adds a reason of its own to sign. When someone allows Prism to record the screen, macOS stores what the app's signature says it is, and holds every later copy to that.

- **Signed ad hoc**, as `scripts/package-macos.sh` does with no certificate, an app is known by the fingerprint of that one build. An update doesn't match. Prism's switch in System Settings still looks on, but macOS refuses it, and turning the switch off and on again doesn't help. Prism has to be removed from the list and allowed again.
- **Signed with a certificate**, it's known by its bundle identifier and the certificate. Every build signed with the same certificate matches, so the permission stays.

The certificate doesn't have to come from Apple for that. One you make yourself does it, but macOS still stops the first start of a downloaded copy until the person chooses Open Anyway. Only a Developer ID certificate, from Apple's paid programme, and Apple's notarization take that away.

Releases are signed with a certificate made for the purpose. `scripts/package-macos.sh` signs with whatever one of these names:

- `PRISM_SIGN_WITH`: a program that signs the app itself, given the app and its bundle identifier. It's for a key in a locked keychain, which the program opens only while it signs.
- `PRISM_SIGN_IDENTITY`: a certificate in a keychain macOS already searches, by its name or SHA-1.

The script has the release certificate's SHA-1 in it, as `RELEASE_CERTIFICATE`, and checks the signed app against it. A build signed any other way comes out as `Prism-<version>-test.dmg`, so it isn't taken for the release. Whichever certificate it is:

- **Keep to it.** A release signed with another one, or with none, makes everyone allow Prism again, once.
- **Keep the key safe, and a copy of it.** With it, someone could make a program that macOS takes for Prism, and that has the permission wherever Prism does.
- **Don't use an "Apple Development" certificate.** It has its owner's email address in its name. The script refuses one.

## How it's tested

- The build on GitHub (`.github/workflows/ci.yml`) makes a throwaway certificate, trusts it on the build machine only, and runs the packaging script with it. That checks the signing steps, that Prism reads the signed installer's publisher and rejects a copy of it with one byte changed, and that the signed installer passes the whole check an update gets.
- To run the same check here, set `PRISM_TEST_SIGNED_FILE` to a file signed by a certificate this computer trusts and `PRISM_TEST_SIGNER` to part of its subject, then run `cargo test -p prism-windows signature`.
- What an update is allowed to replace is decided in `platforms/windows/src/signature.rs`, with tests for each row of the table above.
- That the file checked is the file started is tested in `platforms/windows/src/update.rs`: a real program is held, can't be changed or moved by anything else meanwhile, is moved into place by that hold, and is run from there.
