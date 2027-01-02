<?php
// Kandelo demo images: the admin email is a placeholder and the install date
// is the build's fixed epoch, so WordPress would interrupt every login to ask
// whether the address is still correct. The question has no meaning here.
add_filter( 'admin_email_check_interval', '__return_zero' );
