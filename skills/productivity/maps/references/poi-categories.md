# Place Categories and OpenStreetMap Tags

Use the tag in Overpass as `["key"="value"]` and in Photon as
`osm_tag=key:value`. Categories with two tags need both (Overpass: one
statement per tag inside the union; Photon: two requests).

| Category | Tag(s) |
|---|---|
| restaurant | amenity=restaurant |
| cafe | amenity=cafe |
| bar | amenity=bar |
| bakery | shop=bakery, amenity=bakery |
| convenience store | shop=convenience |
| supermarket | shop=supermarket |
| bookshop | shop=books |
| laundry | shop=laundry |
| hospital | amenity=hospital |
| pharmacy | amenity=pharmacy |
| doctor | amenity=doctors |
| dentist | amenity=dentist |
| veterinary | amenity=veterinary |
| hotel | tourism=hotel |
| guest house | tourism=guest_house |
| camp site | tourism=camp_site |
| atm | amenity=atm |
| bank | amenity=bank |
| gas station | amenity=fuel |
| parking | amenity=parking |
| car wash | amenity=car_wash |
| car rental | amenity=car_rental |
| bicycle rental | amenity=bicycle_rental |
| taxi | amenity=taxi |
| airport | aeroway=aerodrome |
| train station | railway=station |
| bus stop | highway=bus_stop |
| museum | tourism=museum |
| zoo | tourism=zoo |
| cinema | amenity=cinema |
| theatre | amenity=theatre |
| nightclub | amenity=nightclub |
| park | leisure=park |
| playground | leisure=playground |
| gym | leisure=fitness_centre |
| swimming pool | leisure=swimming_pool |
| stadium | leisure=stadium |
| school | amenity=school |
| university | amenity=university |
| library | amenity=library |
| police | amenity=police |
| fire station | amenity=fire_station |
| post office | amenity=post_office |
| church | amenity=place_of_worship + religion=christian |
| mosque | amenity=place_of_worship + religion=muslim |
| synagogue | amenity=place_of_worship + religion=jewish |

Useful tags on results: `name`, `addr:street`, `addr:housenumber`,
`addr:postcode`, `addr:city`, `opening_hours`, `phone`, `website`,
`cuisine`, `wheelchair`.

Anything not listed: the OpenStreetMap wiki's "Map features" page lists the
tags (`https://wiki.openstreetmap.org/wiki/Map_features`).
