# xurl Command Details

All commands print JSON shaped like the X API v2:
`{"data": {"id": "1234567890", "text": "Hello world!"}}`; errors are JSON
too (`{"errors": [{"message": "Not authorized", "code": 403}]}`) with a
non-zero exit code.

## Posting

```bash
xurl post "Hello world!"
xurl post "Check this out" --media-id MEDIA_ID
xurl post "Two pictures" --media-id 111 --media-id 222
xurl reply 1234567890 "Great point!"
xurl reply https://x.com/user/status/1234567890 "Agreed!"
xurl reply 1234567890 "Look at this" --media-id MEDIA_ID
xurl quote 1234567890 "Adding my thoughts"
xurl delete 1234567890
```

## Reading and Search

```bash
xurl read 1234567890
xurl read https://x.com/user/status/1234567890
xurl search "golang"
xurl search "from:XDevelopers" -n 20
xurl search "#buildinpublic lang:en" -n 15
```

`xurl search` queries X as the signed-in account and returns raw post
objects (IDs, authors, full text) that can be acted on directly.

X Articles: use raw mode, request the `article` tweet field, and read
`data.article.plain_text` from the response:

```bash
xurl '/2/tweets/POST_ID?expansions=author_id&tweet.fields=created_at,lang,public_metrics,conversation_id,referenced_tweets,article'
```

## Users, Timeline, Mentions

```bash
xurl whoami
xurl user XDevelopers
xurl timeline -n 25
xurl mentions -n 20
```

## Engagement

```bash
xurl like 1234567890          ;  xurl unlike 1234567890
xurl repost 1234567890        ;  xurl unrepost 1234567890
xurl bookmark 1234567890      ;  xurl unbookmark 1234567890
xurl bookmarks -n 20
xurl likes -n 20
```

## Social Graph

```bash
xurl follow @XDevelopers      ;  xurl unfollow @XDevelopers
xurl following -n 50          ;  xurl followers -n 50
xurl following --of XDevelopers -n 20
xurl followers --of XDevelopers -n 20
xurl block @spammer           ;  xurl unblock @spammer
xurl mute @noisy              ;  xurl unmute @noisy
```

## Direct Messages

```bash
xurl dm @someuser "Hey, saw your post!"
xurl dms -n 25
```

## Media

```bash
xurl media upload photo.jpg                  # type detected; prints the media id
xurl media upload --media-type image/jpeg --category tweet_image photo.jpg
xurl media upload video.mp4
xurl media status MEDIA_ID                   # videos need server-side processing
xurl media status --wait MEDIA_ID
xurl post "Caption" --media-id MEDIA_ID
```

## Raw API Mode

```bash
xurl /2/users/me                                   # GET
xurl -X POST /2/tweets -d '{"text":"Hello world!"}'
xurl -X DELETE /2/tweets/1234567890
xurl -H "Content-Type: application/json" /2/some/endpoint
xurl https://api.x.com/2/users/me                  # full URLs work too
xurl -s /2/tweets/search/stream                    # force streaming
```

Streaming endpoints (`/2/tweets/search/stream`, `/2/tweets/sample/stream`,
`/2/tweets/sample10/stream`) are detected automatically. A stream does not
end on its own; avoid it in Oscar unless the user wants a bounded capture
and you can stop it.

## Global Flags

| Flag | Short | Meaning |
|---|---|---|
| `--app` | | use a specific registered app |
| `--auth` | | force `oauth1`, `oauth2`, or `app` auth |
| `--username` | `-u` | which signed-in account to use |
| `--trace` | `-t` | add an `X-B3-Flags: 1` trace header |
| `--verbose` | `-v` | forbidden: prints auth headers |

## Multiple Apps and Accounts

Each app keeps its own tokens. Switch the default with
`xurl auth default APP [USERNAME]`, or use `--app NAME` for one request.
With several accounts on one app, choose with `-u USERNAME`. Listing and
removing apps (`xurl auth apps list`, `xurl auth apps remove NAME`) is
harmless; adding apps involves secrets and is the user's job.

Commands that need the caller's user ID (like, repost, bookmark, follow)
fetch it from `/2/users/me` first; an auth failure there shows up as an auth
error on the action.
