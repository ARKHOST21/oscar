# Overpass Queries

Overpass returns complete OpenStreetMap data for an area. Public servers
are busy: queries often take 20-60 seconds, which is longer than
`web_fetch` waits, so run them with `curl` in host mode. In workspace mode
try `web_fetch` with a small radius once, then fall back to Photon (see
SKILL.md).

## Running a Query

```bash
curl -s --max-time 90 -A 'Oscar-Agent maps skill' -G https://overpass-api.de/api/interpreter \
  --data-urlencode 'data=QUERY' > places.json
```

`-G --data-urlencode` builds the GET URL and escapes the query. If the main
server answers 429 or 504, wait a minute and retry once; do not loop.

## Templates

Around a point (radius in metres, lat then lon):

```
[out:json][timeout:60];
(
  node["amenity"="cafe"](around:500,48.8584,2.2945);
  way["amenity"="cafe"](around:500,48.8584,2.2945);
);
out center 20;
```

Inside a bounding box (south, west, north, east):

```
[out:json][timeout:60];
(
  node["amenity"="restaurant"](40.75,-74.00,40.77,-73.98);
  way["amenity"="restaurant"](40.75,-74.00,40.77,-73.98);
);
out center 30;
```

Several categories at once: add one `node` and one `way` line per tag inside
the parentheses. A category with two tags (bakery: `shop=bakery` and
`amenity=bakery`) works the same way.

Extra filters, appended to each statement:

- religion: `["amenity"="place_of_worship"]["religion"="muslim"]`
- a name match: `["name"~"pizza",i]`
- only places with opening hours: `["opening_hours"]`

`out center N` returns at most N elements; ways get a `center` with
`lat`/`lon` instead of their full outline.

## Reading the Result

`elements[]` items have `type` (node or way), `lat`/`lon` (nodes) or
`center.lat`/`center.lon` (ways), and `tags` with `name`, address fields,
`opening_hours`, `phone`, `website`. Unnamed elements are common; skip them
unless the user asked for every match. Sort by straight-line distance from
the search point (the haversine snippet in SKILL.md) before presenting.

## Area by Name

To search a named city or district, get its bounding box from Nominatim
(`boundingbox` is `[south, north, west, east]`) and reorder it to
`(south, west, north, east)` for the bbox template. Large areas return
thousands of elements; keep the `out` limit modest.
