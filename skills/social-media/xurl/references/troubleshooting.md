# xurl Troubleshooting

Fixes that involve credentials are for the user to run in their own
terminal; describe them, do not run them.

| Symptom | Cause | Fix (by the user) |
|---|---|---|
| Auth errors right after a successful sign-in | Token saved to the built-in `default` app, which has no client ID or secret | `xurl auth oauth2 --app my-app`, then `xurl auth default my-app` |
| `unauthorized_client` during sign-in | App type set to "Native App" in the X dashboard | Change it to "Web app, automated app or bot" in User Authentication Settings |
| `UsernameNotFound` or 403 on `/2/users/me` after sign-in | X did not return the username | `xurl auth oauth2 --app my-app THEIR_HANDLE` (xurl 1.1.0 or newer) |
| 401 on every request | Expired token or wrong default app | `xurl auth status`; make sure `▸` marks an app with an oauth2 user |
| 403 on one specific action | Missing scope or plan permission | Sign in again with `xurl auth oauth2`; check the plan |
| `client-forbidden` or `client-not-enrolled` | The app is not enrolled in a usable package | Developer dashboard: move the app to a paid package and the production environment |
| `CreditsDepleted` | No API credit left | Add credit in the developer console's billing page |
| `media processing failed` on an image | Upload defaulted to a video category | Upload with `--category tweet_image --media-type image/png` (or `image/jpeg`) |
| 429 | Rate limit | Wait and retry later; do not loop |
| Two "Client Secret" fields in the dashboard | Dashboard labelling quirk: one is the Client ID | Confirm on the "Keys and tokens" page |

When `xurl auth status` shows no apps at all, the one-time setup in SKILL.md
has not been done on this machine for this user account.
