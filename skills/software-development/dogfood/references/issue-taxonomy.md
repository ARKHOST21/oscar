# Issue Taxonomy

Give every finding one severity and one category. When in doubt between two
severities, ask how many users hit it and whether they can still finish
what they came to do.

## Severity

**Critical**: a core task is impossible, data is lost, or users are exposed.
- Blank page, crash loop, or an error page on a main route.
- Login, sign-up or checkout cannot be completed by anyone.
- A form appears to save but the data is gone afterwards.
- Payment taken without the order being placed; duplicate charges.
- Secrets, tokens or another user's data visible in the page or console.

**High**: a key feature is broken for many users, though a workaround may
exist.
- A main button or link does nothing, or works only after a reload.
- Search returns nothing for queries that should match.
- Valid input rejected by validation.
- Navigation leads to a 404 or the wrong page.
- Uncaught exceptions on core pages.

**Medium**: noticeable, makes the product worse, but tasks still get done.
- Overlapping or misaligned layout; content cut off at phone width.
- Broken images or missing icons.
- Pages that take more than about 3 seconds to become usable.
- Bad input accepted silently, or rejected with no message.
- Fields without labels, buttons without names, keyboard traps.
- Repeated console warnings that point at misconfiguration.

**Low**: polish.
- Typos, inconsistent capitalization, placeholder copy left in.
- Small spacing or alignment differences between similar pages.
- Missing favicon or page title.
- Debug output left in the console.
- Minor contrast issues that still pass WCAG AA.

## Category

**Functional**: the feature does not do what it should: controls that don't
respond, forms that don't submit or submit the wrong thing, flows that cannot
be finished, wrong data shown.

**Visual**: how the page looks: layout breaks, overlap, hidden or clipped
content, broken media, inconsistent styling, failures at some widths.

**Accessibility**: barriers for people using keyboards, screen readers or
zoom: missing alt text or labels, unreachable controls, invisible focus,
poor contrast, no page language.

**Console and network**: what the page reports about itself: uncaught
errors, rejected promises, failed requests (4xx, 5xx), CORS errors, mixed
content, noisy logging.

**UX**: it works but is hard to use: no feedback after an action, no loading
state, confusing navigation, unhelpful error messages, destructive actions
without confirmation, inconsistent patterns.

**Content**: the words and media: typos, placeholder or outdated text, empty
sections, dead outgoing links, misleading labels.

**Performance**: slow loads, slow responses to input, very large or slow
resources (use the timing recipes for numbers).
