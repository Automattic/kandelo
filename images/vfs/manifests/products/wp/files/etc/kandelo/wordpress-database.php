<?php
define('DB_NAME', 'wordpress');
define('DB_USER', '');
define('DB_PASSWORD', '');
define('DB_HOST', '');

define('DB_DIR', defined('WP_CONTENT_DIR') ? WP_CONTENT_DIR . '/database/' : '/var/lib/wordpress/sqlite/');
define('DB_FILE', 'wordpress.db');
