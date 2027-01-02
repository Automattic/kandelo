<?php
// The site's address comes from each request (see wp-config.php), so the `home`
// and `siteurl` options that the image build's installer stored must not win.
if ( defined( 'WP_HOME' ) ) {
    add_filter( 'pre_option_home', static function () { return WP_HOME; } );
    add_filter( 'option_home', static function () { return WP_HOME; } );
}
if ( defined( 'WP_SITEURL' ) ) {
    add_filter( 'pre_option_siteurl', static function () { return WP_SITEURL; } );
    add_filter( 'option_siteurl', static function () { return WP_SITEURL; } );
}
