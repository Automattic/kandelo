<?php
// The computer's readiness probe (demo.json `probePath`): "ready" once PHP can
// read the installed site from MariaDB.
mysqli_report(MYSQLI_REPORT_OFF);

$mysqli = mysqli_init();
if (!$mysqli) {
    http_response_code(503);
    header('Content-Type: text/plain');
    echo "mysqli init failed\n";
    exit;
}

if (defined('MYSQLI_OPT_CONNECT_TIMEOUT')) {
    mysqli_options($mysqli, MYSQLI_OPT_CONNECT_TIMEOUT, 2);
}

$connected = @mysqli_real_connect(
    $mysqli,
    'localhost',
    'root',
    '',
    'wordpress',
    0,
    '/run/mysqld/mysql.sock'
);

if (!$connected) {
    http_response_code(503);
    header('Content-Type: text/plain');
    echo "mariadb unavailable: " . mysqli_connect_error() . "\n";
    exit;
}

$result = @mysqli_query(
    $mysqli,
    "SELECT option_value FROM wp_options WHERE option_name = 'siteurl' LIMIT 1"
);

if (!$result) {
    http_response_code(503);
    header('Content-Type: text/plain');
    echo "wordpress database unavailable: " . mysqli_error($mysqli) . "\n";
    mysqli_close($mysqli);
    exit;
}

$row = mysqli_fetch_row($result);
if (!$row || $row[0] === '') {
    http_response_code(503);
    header('Content-Type: text/plain');
    echo "wordpress siteurl missing\n";
    mysqli_close($mysqli);
    exit;
}

mysqli_close($mysqli);
header('Content-Type: text/plain');
echo "ready\n";
