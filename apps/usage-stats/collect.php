<?php
/**
 * Kandelo anonymous usage-stats collector.
 *
 * The browser app posts batches of catalogued events here. Every accepted
 * event only adds to daily counters: no event row, identifier, address,
 * user agent or timestamp finer than a UTC day is stored. See
 * apps/usage-stats/README.md for the privacy rules and the event catalog.
 *
 * One file serves both supported hosts:
 *
 * - WP Cloud (and any PHP host): MySQL through mysqli, configured by the
 *   site's DB_HOST, DB_USER, DB_PASSWORD and DB_NAME (environment, server
 *   variables or constants). Rate limiting keys on REMOTE_ADDR.
 * - Spacefast: the native PHP Function runtime's sf_db(). Rate limiting keys
 *   on the platform-verified sf_auth() identity, as the CORS proxy does.
 *
 * The catalog is embedded at build time by apps/usage-stats/build.mjs, so
 * the deployed file never reads a sibling file and cannot drift from the
 * browser build that shipped with it.
 */
declare(strict_types=1);

const KANDELO_USAGE_SCHEMA = 'kandelo-usage/1';
const KANDELO_USAGE_MAX_BODY_BYTES = 16384;
const KANDELO_USAGE_MAX_EVENTS = 64;
const KANDELO_USAGE_MAX_PROPS = 12;
// A page load sends a few batches; this admits bursts from several tabs on
// one network while bounding how fast one source can inflate counters.
const KANDELO_USAGE_RATE_CAPACITY = 120;
const KANDELO_USAGE_RATE_REFILL_PER_SECOND = 1;

$kandelo_usage_catalog = json_decode(<<<'KANDELO_USAGE_CATALOG'
__KANDELO_USAGE_CATALOG__
KANDELO_USAGE_CATALOG, true);

function kandelo_usage_handle_request($catalog): void {
    header('Cache-Control: no-store');
    header('X-Content-Type-Options: nosniff');
    $method = $_SERVER['REQUEST_METHOD'] ?? 'GET';
    if ($method !== 'POST') {
        header('Allow: POST');
        kandelo_usage_respond(405);
        return;
    }
    // Same-origin only: the app posts to its own deployment. Requiring the
    // browser-supplied Origin (or Referer) to name this host keeps other
    // sites from writing counters through visitors' browsers.
    if (!kandelo_usage_is_same_origin()) {
        kandelo_usage_respond(403);
        return;
    }
    if (!is_array($catalog) || ($catalog['schema'] ?? null) !== KANDELO_USAGE_SCHEMA) {
        error_log('Kandelo usage stats: embedded catalog is missing or invalid');
        kandelo_usage_respond(503);
        return;
    }
    $length = (int) ($_SERVER['CONTENT_LENGTH'] ?? 0);
    if ($length > KANDELO_USAGE_MAX_BODY_BYTES) {
        kandelo_usage_respond(413);
        return;
    }
    $body = kandelo_usage_read_body();
    if ($body === null || strlen($body) > KANDELO_USAGE_MAX_BODY_BYTES) {
        kandelo_usage_respond(413);
        return;
    }
    $payload = json_decode($body, true);
    if (!is_array($payload) || ($payload['schema'] ?? null) !== KANDELO_USAGE_SCHEMA
        || !is_array($payload['events'] ?? null) || !array_is_list($payload['events'])) {
        kandelo_usage_respond(400);
        return;
    }
    $bumps = kandelo_usage_collect_bumps($catalog, $payload['events']);

    try {
        $db = kandelo_usage_db();
        kandelo_usage_ensure_tables($db);
        $key = kandelo_usage_rate_key($db);
        if (!kandelo_usage_take_token($db, $key)) {
            kandelo_usage_respond(429);
            return;
        }
        kandelo_usage_store_bumps($db, gmdate('Y-m-d'), $bumps);
        kandelo_usage_respond(204);
    } catch (Throwable $error) {
        // Never disclose SQL, credentials or platform identity records.
        error_log('Kandelo usage stats: ' . get_class($error) . ': ' . $error->getMessage());
        kandelo_usage_respond(503);
    }
}

function kandelo_usage_respond(int $status): void {
    http_response_code($status);
}

function kandelo_usage_read_body(): ?string {
    // The CLI has no request body; contract tests name a file instead.
    $source = defined('KANDELO_USAGE_TEST_BODY_FILE') ? KANDELO_USAGE_TEST_BODY_FILE : 'php://input';
    $body = file_get_contents($source, false, null, 0, KANDELO_USAGE_MAX_BODY_BYTES + 1);
    return is_string($body) ? $body : null;
}

function kandelo_usage_is_same_origin(): bool {
    $host = strtolower((string) ($_SERVER['HTTP_HOST'] ?? ''));
    if ($host === '' || preg_match('/^[a-z0-9.-]+(:\d{1,5})?$/D', $host) !== 1) return false;
    $seen = false;
    foreach (['HTTP_ORIGIN', 'HTTP_REFERER'] as $header) {
        $value = $_SERVER[$header] ?? null;
        if (!is_string($value) || $value === '') continue;
        $seen = true;
        $url = parse_url($value);
        if (!is_array($url) || !in_array($url['scheme'] ?? '', ['http', 'https'], true) || !isset($url['host'])) return false;
        $authority = strtolower($url['host']) . (isset($url['port']) ? ':' . $url['port'] : '');
        if ($authority !== $host) return false;
    }
    return $seen;
}

/**
 * Validate each event against the catalog and reduce it to counter bumps.
 * Unknown events are dropped; an invalid property is dropped while its
 * event still counts, so an older or newer client loses detail, not totals.
 *
 * @return array<string, array{name: string, value: string, count: int}>
 */
function kandelo_usage_collect_bumps(array $catalog, array $events): array {
    $bumps = [];
    foreach (array_slice($events, 0, KANDELO_USAGE_MAX_EVENTS) as $event) {
        if (!is_array($event) || !is_string($event['name'] ?? null)) continue;
        $name = $event['name'];
        $spec = $catalog['events'][$name] ?? null;
        if (!is_array($spec)) continue;
        kandelo_usage_add_bump($bumps, $name, '');
        $props = is_array($event['props'] ?? null) ? $event['props'] : [];
        $valid = [];
        $checked = 0;
        foreach ($props as $prop => $value) {
            if (++$checked > KANDELO_USAGE_MAX_PROPS) break;
            if (!is_string($prop) || !is_string($value)) continue;
            $rule = $spec['props'][$prop] ?? null;
            if ($rule === null || !kandelo_usage_value_allowed($catalog, $rule, $value)) continue;
            $valid[$prop] = $value;
            kandelo_usage_add_bump($bumps, "$name:$prop", $value);
        }
        foreach ($spec['pairs'] ?? [] as $pair) {
            [$first, $second] = $pair;
            if (isset($valid[$first], $valid[$second])) {
                kandelo_usage_add_bump($bumps, "$name:$first+$second", $valid[$first] . '|' . $valid[$second]);
            }
        }
    }
    return $bumps;
}

function kandelo_usage_value_allowed(array $catalog, $rule, string $value): bool {
    // The counter table stores at most 128 ASCII characters per value.
    if ($value === '' || strlen($value) > 128) return false;
    if (is_array($rule)) return in_array($value, $rule, true);
    if (!is_string($rule)) return false;
    if (str_starts_with($rule, 'bucket:')) {
        $labels = $catalog['buckets'][substr($rule, 7)]['labels'] ?? null;
        return is_array($labels) && in_array($value, $labels, true);
    }
    if (str_starts_with($rule, 'pattern:')) {
        $pattern = $catalog['patterns'][substr($rule, 8)] ?? null;
        // Catalog patterns never contain `~`; the catalog tests enforce it.
        return is_string($pattern) && preg_match('~' . $pattern . '~D', $value) === 1;
    }
    return false;
}

function kandelo_usage_add_bump(array &$bumps, string $name, string $value): void {
    $key = $name . "\0" . $value;
    if (isset($bumps[$key])) $bumps[$key]['count']++;
    else $bumps[$key] = ['name' => $name, 'value' => $value, 'count' => 1];
}

function kandelo_usage_ensure_tables(KandeloUsageDb $db): void {
    $db->execute('CREATE TABLE IF NOT EXISTS kandelo_usage_daily (
        day DATE NOT NULL,
        name VARCHAR(96) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
        value VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
        count BIGINT UNSIGNED NOT NULL DEFAULT 0,
        PRIMARY KEY (day, name, value),
        INDEX (name, day)
    )');
    $db->execute('CREATE TABLE IF NOT EXISTS kandelo_usage_rate (
        rate_key CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL PRIMARY KEY,
        tokens INT NOT NULL,
        updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        INDEX (updated_at)
    )');
    $db->execute('CREATE TABLE IF NOT EXISTS kandelo_usage_secret (
        id INT PRIMARY KEY,
        secret CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL
    )');
}

/**
 * A fixed-size HMAC of the visitor's network or platform identity, keyed by
 * a random per-deployment secret. It exists only to bound request rates and
 * is deleted a day after its last use; counters never reference it.
 */
function kandelo_usage_rate_key(KandeloUsageDb $db): string {
    if (function_exists('sf_auth')) {
        $auth = sf_auth();
        $source = $auth['userId'] ?? null;
        if (!is_string($source) || $source === '' || strlen($source) > 256) {
            throw new RuntimeException('Verified identity unavailable');
        }
        $source = 'identity:' . $source;
    } else {
        $source = kandelo_usage_network_source((string) ($_SERVER['REMOTE_ADDR'] ?? ''));
    }
    $db->execute('INSERT IGNORE INTO kandelo_usage_secret (id, secret) VALUES (1, ?)', [bin2hex(random_bytes(32))]);
    $secret = $db->query('SELECT secret FROM kandelo_usage_secret WHERE id = 1')[0]['secret'] ?? null;
    if (!is_string($secret) || preg_match('/^[a-f0-9]{64}$/D', $secret) !== 1) {
        throw new RuntimeException('Rate-limit key unavailable');
    }
    return hash_hmac('sha256', $source, hex2bin($secret));
}

/** IPv6 visitors often hold a whole /64, so it is one rate-limit source. */
function kandelo_usage_network_source(string $address): string {
    if (filter_var($address, FILTER_VALIDATE_IP, FILTER_FLAG_IPV4)) return 'v4:' . $address;
    if (filter_var($address, FILTER_VALIDATE_IP, FILTER_FLAG_IPV6)) {
        $packed = inet_pton($address);
        return 'v6-64:' . inet_ntop(substr($packed, 0, 8) . str_repeat("\0", 8));
    }
    throw new RuntimeException('Remote address unavailable');
}

function kandelo_usage_take_token(KandeloUsageDb $db, string $key): bool {
    $db->execute('DELETE FROM kandelo_usage_rate WHERE updated_at < UTC_TIMESTAMP() - INTERVAL 1 DAY');
    // Assignments run left to right, so the refill reads the previous
    // updated_at before it is replaced. Tokens may go one below zero to
    // record a refusal without an extra statement.
    $db->execute(
        'INSERT INTO kandelo_usage_rate (rate_key, tokens, updated_at) VALUES (?, ?, UTC_TIMESTAMP())
            ON DUPLICATE KEY UPDATE
                tokens = GREATEST(-1, LEAST(?, tokens + ? * GREATEST(0, TIMESTAMPDIFF(SECOND, updated_at, UTC_TIMESTAMP()))) - 1),
                updated_at = UTC_TIMESTAMP()',
        [$key, KANDELO_USAGE_RATE_CAPACITY - 1, KANDELO_USAGE_RATE_CAPACITY, KANDELO_USAGE_RATE_REFILL_PER_SECOND]
    );
    $tokens = $db->query('SELECT tokens FROM kandelo_usage_rate WHERE rate_key = ?', [$key])[0]['tokens'] ?? null;
    return $tokens !== null && (int) $tokens >= 0;
}

function kandelo_usage_store_bumps(KandeloUsageDb $db, string $day, array $bumps): void {
    if ($bumps === []) return;
    $rows = [];
    $values = [];
    foreach ($bumps as $bump) {
        $rows[] = '(?, ?, ?, ?)';
        array_push($values, $day, $bump['name'], $bump['value'], $bump['count']);
    }
    $db->execute(
        'INSERT INTO kandelo_usage_daily (day, name, value, count) VALUES ' . implode(', ', $rows)
            . ' ON DUPLICATE KEY UPDATE count = count + VALUES(count)',
        $values
    );
}

interface KandeloUsageDb {
    public function execute(string $sql, array $values = []): void;
    /** @return list<array<string, mixed>> */
    public function query(string $sql, array $values = []): array;
}

function kandelo_usage_db(): KandeloUsageDb {
    if (function_exists('sf_db')) return new KandeloUsageSpacefastDb(sf_db());
    return KandeloUsageMysqliDb::connect();
}

/** Spacefast's native PHP database handle already binds `?` parameters. */
final class KandeloUsageSpacefastDb implements KandeloUsageDb {
    private $db;
    public function __construct($db) { $this->db = $db; }
    public function execute(string $sql, array $values = []): void { $this->db->execute($sql, $values); }
    public function query(string $sql, array $values = []): array {
        $rows = $this->db->query($sql, $values);
        return is_array($rows) ? $rows : [];
    }
}

final class KandeloUsageMysqliDb implements KandeloUsageDb {
    private mysqli $link;
    private function __construct(mysqli $link) { $this->link = $link; }

    /**
     * WP Cloud provides the site's database through the same DB_* names a
     * wp-config.php uses. DB_HOST follows WordPress: host, host:port or
     * host:/path/to/socket.
     */
    public static function connect(): self {
        $config = [];
        foreach (['HOST', 'USER', 'PASSWORD', 'NAME'] as $name) {
            $value = kandelo_usage_config("KANDELO_USAGE_DB_$name") ?? kandelo_usage_config("DB_$name");
            // Local databases may use an empty password; nothing else may be empty.
            if ($value === null && $name !== 'PASSWORD') throw new RuntimeException("DB_$name is not configured");
            $config[$name] = $value ?? '';
        }
        $host = $config['HOST'];
        $port = null;
        $socket = null;
        if (preg_match('/^(.*?):(\/.+)$/D', $host, $match) === 1) {
            [$host, $socket] = [$match[1] !== '' ? $match[1] : 'localhost', $match[2]];
        } elseif (preg_match('/^(.*):(\d+)$/D', $host, $match) === 1) {
            [$host, $port] = [$match[1], (int) $match[2]];
        }
        mysqli_report(MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT);
        $link = mysqli_init();
        $link->real_connect($host, $config['USER'], $config['PASSWORD'], $config['NAME'], $port, $socket);
        $link->set_charset('utf8mb4');
        return new self($link);
    }

    public function execute(string $sql, array $values = []): void {
        $this->run($sql, $values)->close();
    }

    public function query(string $sql, array $values = []): array {
        $statement = $this->run($sql, $values);
        $result = $statement->get_result();
        $rows = $result ? $result->fetch_all(MYSQLI_ASSOC) : [];
        $statement->close();
        return $rows;
    }

    private function run(string $sql, array $values): mysqli_stmt {
        $statement = $this->link->prepare($sql);
        if ($values !== []) {
            $types = '';
            foreach ($values as $value) $types .= is_int($value) ? 'i' : 's';
            $statement->bind_param($types, ...$values);
        }
        $statement->execute();
        return $statement;
    }
}

function kandelo_usage_config(string $name): ?string {
    $value = getenv($name);
    if (is_string($value) && $value !== '') return $value;
    $value = $_SERVER[$name] ?? null;
    if (is_string($value) && $value !== '') return $value;
    if (defined($name)) {
        $value = constant($name);
        if (is_string($value) && $value !== '') return $value;
    }
    return null;
}

// Run last: the classes above are declared before the request uses them.
// Contract tests define this to call the helpers without handling a request.
if (!defined('KANDELO_USAGE_NO_AUTORUN')) {
    kandelo_usage_handle_request($kandelo_usage_catalog);
}
