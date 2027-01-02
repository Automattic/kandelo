<?php
// The same in every image and on every computer. An image can't know the address
// its site will be reached at, so this takes it from the request: the browser
// host's service worker sends X-Forwarded-Host, -Prefix and -Proto with every
// request. A direct client sends none of them and gets the server root under its
// own scheme.

// The image's database: SQLite, MariaDB, or the one chosen for the site.
require '/etc/kandelo/wordpress-database.php';

define('DB_CHARSET', 'utf8');
define('DB_COLLATE', '');

// Keys and salts are per computer, generated on its first boot. The image
// build's installer defines public placeholders itself before loading this
// file, which is the only case in which they are already defined.
if ( ! defined( 'AUTH_KEY' ) ) {
    require '/etc/kandelo/wordpress-secrets.php';
}

$table_prefix = 'wp_';

define('WP_DEBUG', true);
define('WP_DEBUG_LOG', true);
define('WP_DEBUG_DISPLAY', false);
@ini_set('display_errors', '0');

$kandelo_is_forwarded = isset($_SERVER['HTTP_X_FORWARDED_HOST'])
    || isset($_SERVER['HTTP_X_FORWARDED_PREFIX']);
$kandelo_proto = (!empty($_SERVER['HTTPS']) && $_SERVER['HTTPS'] !== 'off') ? 'https' : 'http';
if ($kandelo_is_forwarded && isset($_SERVER['HTTP_X_FORWARDED_PROTO'])) {
    $kandelo_proto = $_SERVER['HTTP_X_FORWARDED_PROTO'] === 'https' ? 'https' : 'http';
}
// The forwarded prefix is this computer's public path (e.g.
// /computer/humble-chestnut-cove). Build WP_HOME/WP_SITEURL from it so
// WordPress emits links under the computer's own prefix.
$kandelo_app_path = rtrim($_SERVER['HTTP_X_FORWARDED_PREFIX'] ?? '/', '/');
$kandelo_host = $_SERVER['HTTP_X_FORWARDED_HOST'] ?? $_SERVER['HTTP_HOST'] ?? 'localhost';
$_SERVER['HTTP_HOST'] = $kandelo_host;

if ($kandelo_proto === 'https') {
    $_SERVER['HTTPS'] = 'on';
    $_SERVER['REQUEST_SCHEME'] = 'https';
    $_SERVER['SERVER_PORT'] = '443';
    define('FORCE_SSL_ADMIN', true);
}

$kandelo_site_url = $kandelo_proto . '://' . $kandelo_host . $kandelo_app_path;
define('WP_HOME', $kandelo_site_url);
define('WP_SITEURL', $kandelo_site_url);
if (defined('WP_CONTENT_DIR') && !defined('WP_CONTENT_URL')) {
    define('WP_CONTENT_URL', $kandelo_site_url . '/wp-content');
}

define('WP_HTTP_BLOCK_EXTERNAL', true);
define('DISABLE_WP_CRON', true);

if ( defined( 'WP_INSTALLING' ) && WP_INSTALLING && ! function_exists( 'wp_new_blog_notification' ) ) {
    function wp_new_blog_notification( $blog_title, $blog_url, $user_id, $password ) {
        return true;
    }
}

if ( ! defined( 'ABSPATH' ) ) {
    define( 'ABSPATH', __DIR__ . '/' );
}

require_once ABSPATH . 'wp-settings.php';
