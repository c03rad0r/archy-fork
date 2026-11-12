# App launch and signer trust boundary

This note describes the **current safe launch candidate**. It preserves the existing Android Companion app overlay for ordinary apps and the dashboard's embedded `AppSession` iframe in a browser. A manifest's `requires_host_frame` flag is a deliberate exception, not a blanket migration of phone apps into dashboard frames. The mobile node-signer experience still needs physical acceptance before that policy changes.

## Where an app runs

- `neode-ui/src/stores/appLauncher.ts` selects the launch surface. In Companion, an ordinary app uses `openInAppOrNewTab` and the native `openInAppEx`/`openInApp` overlay. In a browser, an embeddable app stays in `AppSession` and its iframe; apps whose manifest says `opens_in_new_tab` use a separate tab. A deep link and the app's visible back/close controls must survive either path.
- `scripts/generate-app-catalog.py` derives launch ports, new-tab status, and `requires_host_frame` from app manifests. `generatedAppSessionConfig.ts` is generated output; change the manifest and regenerate it rather than adding a broad frontend override. In the current safe candidate, `justworks` and `kithmoot` require the host frame. GitWorkshop, Blossom, Gashboard, IndeeHub, and podsteadr retain the existing Companion native overlay while mobile signer parity is unresolved.
- The browser iframe lives in `AppSessionFrame.vue`. A cross-port app keeps its own origin and storage. A same-origin `/app/...` fallback is sandboxed **without** `allow-same-origin`; it cannot read dashboard cookies, DOM, or CSRF state. The sandbox is tied to the current iframe URL and is recalculated when navigation changes origin. `allow` grants clipboard write to the frame and only catalog-verified extra permissions; fullscreen is not implicit.

## Signer and app origin

- The dashboard's `useNostrBridge.ts` accepts a signer request only from the exact mounted frame window **and** the expected app origin. For a same-origin sandboxed frame, the sender origin is `null`; frame-window equality and the expected same-origin URL are both required. Every sign request still requires the existing identity and consent checks. Do not replace these checks with a wildcard origin, relaxed CORS, or automatic signing.
- The known node-provider consumers are GitWorkshop (`archipelago-source`), Blossom, Gashboard, IndeeHub, Kithmoot, and podsteadr. Some also use media, registration, or payment bridges. Their provider script and session must be tested on the surface that actually launches them; the presence of `nostr-provider.js` alone does not prove phone signer behavior.
- GitWorkshop's prior same-origin `/app/archipelago-source` iframe had an **opaque** sandbox origin (`null`) while its NIP-07 provider needed an app-bound signer context. The current browser URL uses the app-gate origin on port 8337 while retaining the compiled `/app/archipelago-source` router base. The gate owns only that app's provider route. Do not repair the opaque-origin failure by adding `allow-same-origin` to dashboard-origin frames, exposing dashboard credentials to app JS, or broadening app-gate routes. The separate Companion overlay can lose the dashboard parent `postMessage` bridge; that mobile signer path remains an acceptance gate, not a source-test pass.

## Pine's two-port rule

Pine launches through its gated HTTP entry port 10380. That entry redirects to its HTTPS UI on 10381 so Web Bluetooth has a secure context. The second port is admitted into FIPS only when the manifest declares a matching HTTPS **UI** interface and a public TCP `auth: none` mapping for the same host port. It is not a general exception for arbitrary service ports or CORS. `scripts/tests/test_generate_app_catalog_ports.py` checks the generated FIPS port list and rejects a UDP, local-only, mismatched, or non-HTTPS declaration. Preserve the redirect and certificate behavior in real browsers.

## Regression gates before changing launch policy

1. **Desktop browser:** verify direct per-app origin and router paths, signer identity/consent, back/forward/close, initial loading/error/success, and no extra iframe reload on panel/overlay changes. Check the same-origin fallback remains opaque. Run at phone and desktop widths for any UI change.
2. **Android Companion:** verify the existing native overlay opens and closes with its phone controls, no speed or visual regression, and deep links/media still work. Test the actual node signer request and return on both phones. Do not infer success from desktop iframe tests or source-only tests.
3. **IPv6 and HTTPS:** verify bracketed IPv6 host URLs keep the app port and expected scheme, app-gate TLS/certificate trust, GitWorkshop's `/app/archipelago-source` base, and Pine's 10380→10381 redirect. A certificate error inside an iframe is a failure, not an invitation to switch to mixed content.
4. **Provider and security:** verify exact frame source/origin binding, explicit consent, app-gate route scope, manifest-generated launch policy, and no broad sandbox/CORS changes. Run the focused `AppSessionFrameAuthority`, `appSessionConfig`, app launcher, and catalog-port tests after changes.

Source tests protect routing and policy invariants. They do not replace installed desktop, mobile, or physical signer acceptance.
