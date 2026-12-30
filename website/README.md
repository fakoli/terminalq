# TerminalQ public site

[terminalq.ai](https://terminalq.ai/) introduces the research service. Visitors can inspect a sample brief, learn about shared rooms and request access. The sandbox has its own sign-in. Client login points to the availability notice until a separate production destination exists.

## Preview

From the repository root, run `python3 -m http.server 8080 --bind 127.0.0.1 --directory website/public` and open [the front page](http://127.0.0.1:8080/). Only `website/public/` belongs in the static release.

## Check a change

Run `./scripts/check-website` from the repository root. It checks the local links, assets, intended destinations and the two copies of the approved Night Wire example. It makes no network requests.

Review the page in a browser at phone and desktop widths, including 320px. Tab through all links and check the section jumps. Confirm that [Open sandbox](https://test.terminalq.dev/) reaches the test service and that [inquiries](https://sekoudoumbouya.com/contact/) reach the contact page. The local Python server uses its own missing-page response. Preview the site's missing-page design at [404.html](http://127.0.0.1:8080/404.html).

## Evidence

The desktop and phone pictures come from the [approved browser captures](../apps/web/e2e/night-wire-baselines/). Preserve their synthetic labels. Compare the copy and figures against the [sample scenario](../crates/terminalq-runtime/src/night_wire_mandate.rs) whenever the approved captures change. The [sharing rules](../prds/terminalq-11-native-accounts.md) describe room roles and the private desk.

The site reuses [app portraits](../apps/web/src/assets/avatars/) and [locally hosted fonts](../apps/web/public/fonts/LICENSES.md). The [font license](public/fonts/OFL.txt) travels with the font files. See [website design](DESIGN.md) for layout and typography.
