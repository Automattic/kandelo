<?php
$kandelo_site_backend = $_SERVER['KANDELO_WORDPRESS_BACKEND'] ?? getenv('KANDELO_WORDPRESS_BACKEND');
$kandelo_backend = $kandelo_site_backend ?: trim((string) @file_get_contents('/etc/kandelo/wordpress-backend'));
if ($kandelo_site_backend) {
    if (!in_array($kandelo_backend, array('sqlite', 'mariadb'), true)) {
        throw new RuntimeException('Unknown WordPress site backend.');
    }
    define('WP_CONTENT_DIR', '/var/lib/wordpress-sites/' . $kandelo_backend . '/wp-content');
}
if ($kandelo_backend === 'sqlite') {
define('DB_NAME', 'wordpress');
define('DB_USER', '');
define('DB_PASSWORD', '');
define('DB_HOST', '');

define('DB_DIR', defined('WP_CONTENT_DIR') ? WP_CONTENT_DIR . '/database/' : '/var/lib/wordpress/sqlite/');
define('DB_FILE', 'wordpress.db');
} elseif ($kandelo_backend === 'mariadb') {
define('DB_NAME', 'wordpress');
define('DB_USER', 'root');
define('DB_PASSWORD', '');
define('DB_HOST', 'localhost');
define('KANDELO_MYSQLI_PERSISTENT', true);
} else {
    throw new RuntimeException('The WordPress database backend has not been selected.');
}
unset($kandelo_backend, $kandelo_site_backend);
