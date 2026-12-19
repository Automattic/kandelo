<?php
$dbPath = '/var/lib/php-demo/demo.db';
$dataDir = dirname($dbPath);

// Seed the demo database lazily. Workers are race-safe: build into a
// per-process temp file, then atomically rename into place. Every worker
// produces identical content, so last-writer-wins is harmless.
if (!file_exists($dbPath)) {
    if (!is_dir($dataDir)) {
        @mkdir($dataDir, 0777, true);
    }
    $tmp = $dbPath . '.' . getmypid() . '.tmp';
    @unlink($tmp);
    try {
        $pdo = new PDO('sqlite:' . $tmp);
        $pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
        $pdo->exec(file_get_contents(__DIR__ . '/seed.sql'));
        $pdo = null;
        @chmod($tmp, 0666);
        if (!file_exists($dbPath)) {
            rename($tmp, $dbPath);
        } else {
            @unlink($tmp);
        }
    } catch (Throwable $e) {
        $pdo = null;
        @unlink($tmp);
    }
}

// One-shot auto-login to the SQLite file on the bare landing request.
if (empty($_GET)) {
    $_POST['auth'] = [
        'driver'   => 'sqlite',
        'server'   => '',
        'username' => '',
        'password' => '',
        'db'       => $dbPath,
    ];
}

function adminer_object() {
    class KandeloAdminer extends Adminer {
        function name() {
            return 'Kandelo SQLite demo';
        }
        function login($login, $password) {
            return true; // single local SQLite file; no credentials needed
        }
        function csp() {
            // Adminer hard-codes 'X-Frame-Options: deny', which blocks the
            // demo from embedding it in the web-preview iframe. Its default
            // CSP has no frame-ancestors directive; adding one makes browsers
            // ignore X-Frame-Options (CSP frame-ancestors takes precedence).
            // The demo shell and the /app iframe are same-origin, so 'self'
            // is sufficient.
            $policies = parent::csp();
            foreach ($policies as $i => $policy) {
                $policies[$i]['frame-ancestors'] = "'self'";
            }
            return $policies;
        }
    }
    return new KandeloAdminer;
}

// Adminer 4.8.1 predates PHP 8 and emits benign warnings (e.g. "array offset
// on null"). Keep them out of the rendered page but still logged to
// php-fpm.log so the compatibility gap stays visible in the real record.
ini_set('display_errors', '0');
ini_set('log_errors', '1');
error_reporting(E_ALL & ~E_DEPRECATED);
include __DIR__ . '/adminer.php';
