<?php
// Kandelo: give this computer its own salt for the published demo admin
// password, on its first request. It is a plugin because WordPress's hash needs
// PHP, and the images have `php-fpm` but no PHP command. A password the owner
// changed no longer matches and stays as it is.
if ( defined( 'WP_INSTALLING' ) && WP_INSTALLING ) {
    return;
}
add_action( 'init', static function () {
    if ( get_option( 'kandelo_admin_hash_resalted' ) ) {
        return;
    }
    $user = get_user_by( 'login', 'admin' );
    if ( $user && wp_check_password( 'password', $user->user_pass, $user->ID ) ) {
        wp_set_password( 'password', $user->ID );
    }
    update_option( 'kandelo_admin_hash_resalted', gmdate( 'c' ), false );
}, 0 );
