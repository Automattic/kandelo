# Anonymous usage stats

A Kandelo deployment can count how its browser app is used: which built-in
images people start, which activities they try, whether network sessions
connect, which WebMCP tools agents call, and where the platform falls short.
The counts guide platform work. They are not analytics about people.

Counting is off unless a deployment opts in at build time. This directory
holds everything the feature consists of:

| File | Role |
|---|---|
| `catalog.json` | The events, their properties and every allowed value. The browser and the collector both validate against it. |
| `collect.php` | The collector for WP Cloud and other PHP hosts. It turns each accepted event into daily counter increments in MySQL. |
| `spacefast.ts` | The same collector as a Spacefast JavaScript Function, writing the same tables. Spacefast no longer runs PHP. |
| `build.mjs` | Embeds the catalog into a deployable copy of the PHP collector. |
| `../browser-demos/lib/usage-stats.ts` | Browser queue, batching, opt-out and catalog checks. |
| `../browser-demos/pages/kandelo/app/usage-events.ts` | Where the app reports each event. |

## The catalog is a living list

The events below are what Kandelo counts **today**. They are not a fixed or
complete set. Events are added when a new question about the platform needs
an answer, and retired when the answer is no longer useful or the feature
they describe changes. Treat the catalog as the current, authoritative
record of what a deployment collects, not as a promise about what it will
collect later.

To add an event:

1. Name the platform question it answers. An event that answers no question
   is not worth its privacy cost.
2. Add it to `catalog.json` with a `description` and the narrowest rule for
   each property (an enum, a bucket, or an ID pattern).
3. Report it from the place where the action actually happens or its result
   becomes known, using `usageStats().count()` or `.once()`.
4. Regenerate the [event catalog](#event-catalog) table below with
   `node apps/usage-stats/build.mjs --readme`. The tests fail if this README
   and `catalog.json` disagree.

To retire an event, delete it from `catalog.json`, remove its reports and
regenerate the table. Its
existing counters stay in the database. The collector drops events it no
longer knows, so a browser still running an older build loses only those
counts, never the whole batch. Removing a property or a value works the same
way: the event still counts, and only the retired detail is dropped.

## Privacy rules

These rules apply to every event, current and future. A change that cannot
meet them does not belong in the catalog.

- **No identifiers.** Nothing identifies a person, a browser, a computer or
  a page load. No cookie, local storage key or session ID is created for
  counting. The only stored preference is a visitor's own opt-out.
- **Counters, not events.** The collector stores only
  `(UTC day, counter name, value) → count`. It keeps no event rows, times,
  addresses, user agents or referrers. A referring site is reported only
  when it is a catalogued site such as a social network, search engine or
  blog host; every other site is `other`.
- **Closed values.** Every property value is a catalogued enum, a bucket
  label, or an ID that a built-in image ships (for example a gallery
  template or an activity key). The app reports `custom` for anything a
  visitor supplied, such as a custom VFS image or an activity it declares.
- **No guest content.** Commands, arguments, environment, paths, file names
  and contents, terminal input and output, URLs, startup scripts, share-link
  payloads, network session names and computer names are never reported,
  not even hashed or bucketed.
- **One property per counter.** Each property increments its own counter.
  An event may declare a few two-property `pairs` where the combination
  answers a real question; wider combinations would start to fingerprint.
- **Server-side checks.** The collector applies the same catalog and drops
  anything it does not allow, so a modified client cannot write arbitrary
  values.
- **Visitor choice.** Counting stays off for browsers that send Global
  Privacy Control or Do Not Track, and the Help dialog lets anyone turn it
  off for their browser.

Rate limiting differs by host. The PHP collector stores a short-lived key:
an HMAC of the visitor's address (IPv6 reduced to its /64), keyed by a
random per-deployment secret, deleted one day after its last request and
never linked to counters. A Spacefast Function sees no visitor address or
identity, so the Spacefast collector keeps one bucket for the whole Space
and stores nothing about visitors at all. A flood there can pause counting
for everyone until the bucket refills; it cannot affect the app. Hosting
platforms may keep their own access logs; those are outside this feature.

## Deployment

Counting is enabled only by a build flag. Without it the browser bundle
contains no collector URL and sends nothing.

**WP Cloud or another PHP host.** Build with a collector path:

```sh
./run.sh build-browser --usage-stats-url usage-stats/collect.php
```

The build ships the collector at `usage-stats/collect.php` with the catalog
embedded. It needs PHP 8.1 or newer with mysqli and reads the site's
database settings from `DB_HOST`, `DB_USER`, `DB_PASSWORD` and `DB_NAME`
(environment, server variables or constants; `KANDELO_USAGE_DB_*` takes
precedence). `DB_HOST` follows WordPress: `host`, `host:port` or
`host:/path/to/socket`.

**Spacefast.** Pass `--usage-stats` to the deployment script:

```sh
node scripts/deploy-spacefast.mjs --space "$KANDELO_SPACE_URL" --usage-stats --publish
```

Spacefast retired PHP Functions in November 2026, so the packager replaces
the portable PHP file with `spacefast.ts`, bundled as a JavaScript Function
at `/usage-stats`. It validates against the same catalog, counts exactly as
`collect.php` does and writes the same tables through the Space's `env.DB`
database. Its rate limit is the Space-wide bucket described above.

The collector accepts only same-origin `POST` requests whose `Origin` or
`Referer` names the serving host. It creates its tables on first use.

## Storage

| Table | Contents |
|---|---|
| `kandelo_usage_daily` | `day`, `name`, `value`, `count`. One row per counter per UTC day. |
| `kandelo_usage_rate` | Rate-limit keys and token counts. Rows expire after a day. |
| `kandelo_usage_secret` | The random HMAC secret for rate-limit keys. |

Each accepted event increments:

- `name` with an empty value: how often the event happened;
- `name:property` with the property's value, once per valid property;
- `name:first+second` with `firstValue|secondValue`, for each declared pair.

For example, a `computer.created` event with `source=library` and
`template=shell` increments `computer.created`,
`computer.created:source = library` and `computer.created:template = shell`.

Useful queries. A counter with an empty value is the event's total; the
others break it down by one property or a declared pair.

```sql
-- Daily totals for one event.
SELECT day, count FROM kandelo_usage_daily
  WHERE name = 'computer.created' AND value = '' ORDER BY day;

-- Every counter for one day, to see what is being recorded.
SELECT name, value, count FROM kandelo_usage_daily
  WHERE day = UTC_DATE() ORDER BY name, value;

-- Most-used built-in templates in the last 30 days.
SELECT value, SUM(count) AS total FROM kandelo_usage_daily
  WHERE name = 'computer.created:template' AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY value ORDER BY total DESC;

-- Where visitors came from in the last 30 days.
SELECT value AS referrer, SUM(count) AS visits FROM kandelo_usage_daily
  WHERE name = 'visit:referrer' AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY value ORDER BY visits DESC;

-- Boots that completed and failed each day.
SELECT day,
       SUM(IF(name = 'boot.completed', count, 0)) AS completed,
       SUM(IF(name = 'boot.failed', count, 0)) AS failed
  FROM kandelo_usage_daily
  WHERE name IN ('boot.completed', 'boot.failed') AND value = ''
  GROUP BY day ORDER BY day;

-- Failed boots by template and the stage they reached. Pair values are
-- "first|second".
SELECT SUBSTRING_INDEX(value, '|', 1) AS template,
       SUBSTRING_INDEX(value, '|', -1) AS stage, SUM(count) AS failures
  FROM kandelo_usage_daily
  WHERE name = 'boot.failed:template+stage' AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY template, stage ORDER BY failures DESC;

-- Activities people try, built-in IDs or custom.
SELECT value AS activity, SUM(count) AS launches FROM kandelo_usage_daily
  WHERE name = 'activity.launched:activity' AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY value ORDER BY launches DESC;

-- WebMCP calls per tool and how many failed.
SELECT SUBSTRING_INDEX(value, '|', 1) AS tool, SUM(count) AS calls,
       SUM(IF(SUBSTRING_INDEX(value, '|', -1) = 'ok', 0, count)) AS failed
  FROM kandelo_usage_daily
  WHERE name = 'webmcp.tool_called:tool+outcome' AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY tool ORDER BY calls DESC;

-- Network sessions created and join results.
SELECT name, value, SUM(count) AS total FROM kandelo_usage_daily
  WHERE name IN ('network.session_created', 'network.join_result:result')
    AND day >= UTC_DATE() - INTERVAL 30 DAY
  GROUP BY name, value ORDER BY name, total DESC;
```

Where to run them:

- **WP Cloud or another PHP host:** any MySQL client connected to the
  site's database, such as `wp db query` or phpMyAdmin.
- **Spacefast:** `sf db console --space "$KANDELO_SPACE_URL"` opens a
  phpMyAdmin console on the Space's database in a browser, where the SQL
  tab runs these queries. The console URL is single-use and grants full SQL
  access, so it is not printed unless you pass `--show-secret`. `sf db`,
  `sf db dump` and `sf db export` read only tables a Space declares to
  Spacefast. The collector creates its tables at runtime, so with CLI 0.8.0
  `sf db` refuses with `runtime_kind_mismatch`; use the console.

## Event catalog

<!-- catalog:start (generated by `node apps/usage-stats/build.mjs --readme`) -->

| Event | Meaning | Properties |
|---|---|---|
| `visit` | A page load of the Kandelo app, counted once per load. | `entry`: `direct`, `vfs_link`, `computer`, `descriptor_link`, `network_invite`, `activity_invite`<br>`script`: `yes`, `no`<br>`engine`: `blink`, `webkit`, `gecko`, `other`<br>`device`: `mobile`, `desktop`<br>`referrer`: `direct`, `internal`, `private-address`, `github`, `spacefast`, `wordpress_com`, `wordpress_org`, `blogger`, `medium`, `substack`, `tumblr`, `ghost`, `dev_to`, `hashnode`, `hacker_news`, `lobsters`, `reddit`, `x`, `bluesky`, `mastodon`, `threads`, `facebook`, `instagram`, `linkedin`, `youtube`, `tiktok`, `discord`, `slack`, `telegram`, `stack_overflow`, `ai_assistant`, `search`, `other`, `unknown`<br>`build`: the deployed commit |
| `capability` | Browser features present on this page load, counted once per load. Each feature is its own counter. | `cross_origin_isolated`: `yes`, `no`<br>`opfs`: `yes`, `no`<br>`webgpu`: `yes`, `no`<br>`webgl2`: `yes`, `no`<br>`audioworklet`: `yes`, `no`<br>`webmcp`: `yes`, `no` |
| `coi_reload` | The app reloaded itself to become cross-origin isolated, and whether that worked. | `result`: `recovered`, `failed` |
| `library.loaded` | The computer library as first read on this page load. | `saved`: `0`, `1`, `2-5`, `6-20`, `21+`<br>`temporary`: `0`, `1`, `2-5`, `6-20`, `21+`<br>`storage_protected`: `yes`, `no` |
| `page.end` | The page was hidden or closed. Counted once per load. | `visible`: `<1m`, `1-5m`, `5-30m`, `30m-2h`, `2h+`<br>`computers_started`: `0`, `1`, `2-5`, `6-20`, `21+` |
| `computer.created` | A new computer was added to the library. Its template is the built-in product it was made from, or custom. | `source`: `page_load`, `library`, `import`, `webmcp`<br>`template`: a built-in ID, or `custom`<br>`retention`: `temporary`, `saved` |
| `computer.mount` | One mount kind in a newly created computer's boot descriptor, counted once per kind. | `kind`: `image`, `package-layer`, `inline-overlay`, `remote-overlay`, `scratch`, `opfs`, `lazy-http`, `archive`, `git`, `cas`, `encrypted`, `device`<br>`root`: `built_in`, `custom`<br>pair `kind+root` |
| `computer.custom_image` | A computer was created from a root image that is not a built-in template. | `location`: `same_origin`, `github`, `spacefast`, `other_https`, `local_file`, `other` |
| `computer.kept` | A temporary computer was kept as a saved computer. | `template`: a built-in ID, or `custom` |
| `computer.opened` | A computer already in the library was booted again. | `template`: a built-in ID, or `custom`<br>`retention`: `temporary`, `saved`<br>`idle`: `same-day`, `1-7d`, `8-30d`, `31-90d`, `90d+` |
| `computer.deleted` | A computer was deleted from the library. | `retention`: `temporary`, `saved`<br>`age`: `same-day`, `1-7d`, `8-30d`, `31-90d`, `90d+` |
| `computer.switched` | A different computer was booted without reloading the page. | — |
| `boot.completed` | A computer reached the running state. | `template`: a built-in ID, or `custom`<br>`duration`: `<1s`, `1-5s`, `5-15s`, `15-60s`, `1-5m`, `5m+`<br>`image`: `download`, `opfs`<br>`image_size`: `<1MB`, `1-10MB`, `10-100MB`, `100MB-1GB`, `1GB+`<br>pair `template+duration` |
| `boot.failed` | A computer failed to start. | `template`: a built-in ID, or `custom`<br>`stage`: `destroying`, `download`, `mount`, `decompress`, `kernel`, `init`, `startup_script`, `unknown`<br>pair `template+stage` |
| `activity.launched` | An activity was started. Built-in computers report the activity's package or image identity; other computers report custom, and a terminal request never reports its command. | `activity`: a built-in ID, or `custom`<br>`kind`: `package`, `image`, `terminal_request`<br>`surface`: `web`, `terminal`, `display`<br>`display`: `kms`, `framebuffer` |
| `activity.dependency` | A file an activity depends on was obtained. | `source`: `local`, `installed`, `file`, `network`<br>`result`: `ok`, `error`<br>`size`: `<1MB`, `1-10MB`, `10-100MB`, `100MB-1GB`, `1GB+` |
| `demo_action.run` | A demo guide action was run. | `kind`: `terminal.run`, `terminal.write`, `web.wordpressLogin`<br>`result`: `ok`, `error` |
| `pane.opened` | A dock pane or dialog was opened. | `pane`: `library`, `gallery`, `activities`, `internals`, `network`, `services`, `share`, `help`, `export`, `credits`, `demo_guide` |
| `view.selected` | The machine view was switched. | `view`: `web`, `graphics`, `terminal` |
| `internals.tab` | A System Internals tab was selected. | `tab`: `syslog`, `procs`, `vfs`, `lazy-load`, `config`, `syscalls` |
| `terminal.created` | An interactive terminal was created. | `via`: `dock`, `webmcp` |
| `service.changed` | A service was started, stopped, enabled or disabled from the Services panel. Built-in computers report the service ID; other computers report custom. | `action`: `start`, `stop`, `enable`, `disable`<br>`service`: a built-in ID, or `custom`<br>`result`: `ok`, `error` |
| `touch_controls.used` | The on-screen touch controls were used. Counted once per load. | — |
| `theme.set` | The theme mode was changed. | `mode`: `light`, `dark`, `auto` |
| `link.opened` | An outbound project link was followed. | `link`: `feedback`, `blog`, `github` |
| `files.sent` | Files were offered to the computer, counted when the batch finishes. | `source`: `drop`, `picker`, `paste`, `share`, `api`<br>`items`: `0`, `1`, `2-5`, `6-20`, `21+`<br>`size`: `<1MB`, `1-10MB`, `10-100MB`, `100MB-1GB`, `1GB+`<br>`outcome`: `done`, `failed` |
| `files.unreadable` | Dropped items could not be read by the browser. | — |
| `files.saved` | A file produced by the computer was saved to the visitor's device. | — |
| `clipboard.paste` | Text was pasted into a computer that supports the clipboard. | `result`: `ok`, `unsupported`, `no-agent`, `too-large`, `invalid-text`, `agent-error`, `superseded`, `timeout` |
| `clipboard.copy` | Text was copied out of a computer that supports the clipboard. | — |
| `preview.opened` | The web preview was opened. | `via`: `dialog`, `activity`, `webmcp`<br>`target`: `localhost`, `peer` |
| `preview.navigated` | The web preview's address bar navigated to a new page. | — |
| `lazy_download` | A file, tree or archive that the computer loads on first use finished downloading. | `kind`: `file`, `tree`, `archive`<br>`result`: `complete`, `error`<br>`size`: `<1MB`, `1-10MB`, `10-100MB`, `100MB-1GB`, `1GB+`<br>`duration`: `<1s`, `1-5s`, `5-15s`, `15-60s`, `1-5m`, `5m+` |
| `share.link` | A share link was copied or opened from the Share dialog. | `action`: `copy`, `open`<br>`tier`: `tiny`, `shareable`, `power-user`, `extended`<br>`script`: `yes`, `no` |
| `launch_link.created` | A WebMCP agent created a launch link. | `script`: `yes`, `no` |
| `network.session_created` | This computer started hosting a network session. | — |
| `network.join_attempted` | This computer tried to join a network session. | — |
| `network.join_result` | A join attempt finished. | `result`: `connected`, `timeout`, `ice_failed`, `signalling_error`, `not_found`, `full`, `other`<br>`duration`: `<1s`, `1-5s`, `5-15s`, `15-60s`, `1-5m`, `5m+`<br>`engine`: `blink`, `webkit`, `gecko`, `other`<br>pair `result+engine` |
| `network.session_ended` | This computer left or lost a network session. | `role`: `host`, `member`<br>`length`: `<1m`, `1-5m`, `5-30m`, `30m-2h`, `2h+`<br>`peak_members`: `0`, `1`, `2-5`, `6-20`, `21+` |
| `webmcp.tools_registered` | Tools were registered with the browser's WebMCP agent interface. | `built_in`: `0`, `1`, `2-5`, `6-20`, `21+`<br>`image`: `0`, `1`, `2-5`, `6-20`, `21+` |
| `webmcp.tool_called` | A WebMCP agent called a tool. | `tool`: `list_profiles`, `launch_computer`, `get_computer_status`, `run_command`, `read_job`, `cancel_job`, `list_terminals`, `create_terminal`, `switch_terminal`, `send_terminal_input`, `read_terminal_output`, `list_files`, `read_file`, `write_file`, `navigate_preview`, `read_logs`, `create_launch_link`, `export_disk_image`, `image_tool`<br>`outcome`: `ok` or an error code<br>pair `tool+outcome` |
| `audio.started` | Guest audio output started. Counted once per load. | — |
| `persistence.warning_shown` | The warning about saved computers was shown. | — |
| `process.crashed` | A guest process exited with status 128+N for a fatal signal N, which the host reports when a signal ends a process. | `signal`: `SIGILL`, `SIGABRT`, `SIGBUS`, `SIGFPE`, `SIGSEGV`, `SIGSYS` |

<!-- catalog:end -->

### Not counted today

Some useful questions have no honest source in the app yet. They stay out of
the catalog until the platform exposes the real state, rather than being
guessed from text or UI:

- **Refused syscalls.** The kernel records each `ENOSYS` in its message ring
  (see `crates/runtime-core/src/kmsg.rs`), but the ring is only readable
  inside the guest. Counting it needs a kernel-to-host channel, which is a
  host-adapter change.
- **Image cache hits.** Root images are fetched with `cache: "no-store"`, and
  the service worker reports no cache result to the page.
- **CORS proxy use.** Proxied requests run in the service worker and the
  kernel worker, which the page does not observe.
- **Share-link script consent.** A link's startup script runs without a
  consent step, so there is no accept or decline to count.
- **Out-of-memory, graphics-context and persistence-error classes.** The app
  reports these only as free-text messages, so it cannot classify them.
- **Activity exit status.** An activity owns its login shell's job, not the
  command it started, so its result would describe the shell.

## Validation

```sh
# Catalog and README agreement.
scripts/dev-shell.sh npm --prefix apps/usage-stats test

# Both collectors against real MariaDB: the PHP collector through mysqli,
# including every query in this README, and the Spacefast JavaScript
# collector through a D1-shaped database, checked against the PHP one on the
# same input.
tools="$(nix build --impure --no-link --print-out-paths -f apps/signalling/spacefast/test/tools.nix)"
scripts/dev-shell.sh env KANDELO_SIGNALLING_TEST_TOOLS="$tools" npm --prefix apps/usage-stats run test:database

# The real app in Chromium, Firefox and WebKit with counting on: what the
# browser sends, GPC and Do Not Track, and the Help opt-out. Needs no image;
# browser demos CI runs it.
scripts/dev-shell.sh bash -c 'cd apps/browser-demos &&
  npx playwright test --config playwright.usage-stats.config.ts'

# Local only: a booted partial shell image counted through the real PHP
# collector into MariaDB. CI has neither the image nor PHP and MariaDB.
./run.sh partial shell
scripts/dev-shell.sh env KANDELO_SIGNALLING_TEST_TOOLS="$tools" bash -c 'cd apps/browser-demos &&
  npx playwright test --config playwright.usage-stats-collector.config.ts --project=chromium'
```

The browser-side normalisation and batching unit tests run with
`npm --prefix apps/browser-demos run test:unit`.
