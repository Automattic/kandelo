/**
 * The computer's WordPress keys and salts (`AUTH_KEY` ... `NONCE_SALT`), which
 * sign login cookies and nonces. They are not in the image: the image is
 * byte-reproducible, so anything it carries is known to everyone who can
 * build or download it, and every computer booted from it would share them.
 * The image's `wordpress-secrets` first-boot service writes this file from
 * the computer's own entropy before PHP-FPM starts, and keeps it on later
 * boots of the same computer (`/usr/sbin/kandelo-wordpress-secrets`).
 * Until then it is a placeholder that stops WordPress with an explanation,
 * never a silent fallback.
 */
export const WORDPRESS_SECRETS_PATH = "/etc/kandelo/wordpress-secrets.php";

/** The eight constants `WORDPRESS_SECRETS_PATH` defines. */
export const WORDPRESS_SECRET_NAMES = [
  "AUTH_KEY",
  "SECURE_AUTH_KEY",
  "LOGGED_IN_KEY",
  "NONCE_KEY",
  "AUTH_SALT",
  "SECURE_AUTH_SALT",
  "LOGGED_IN_SALT",
  "NONCE_SALT",
] as const;

const MYSQLI_REAL_CONNECT_HOST_ARG = "mysqli_real_connect( $this->dbh, $host, $this->dbuser";
const MYSQLI_PERSISTENT_HOST_EXPR =
  "( defined( 'KANDELO_MYSQLI_PERSISTENT' ) && KANDELO_MYSQLI_PERSISTENT && 0 !== strpos( $host, 'p:' ) ) ? 'p:' . $host : $host";

export function patchWordPressMysqliPersistentSource(source: string): string {
  if (source.includes(MYSQLI_PERSISTENT_HOST_EXPR)) {
    return source;
  }
  return source.replaceAll(
    MYSQLI_REAL_CONNECT_HOST_ARG,
    `mysqli_real_connect( $this->dbh, ${MYSQLI_PERSISTENT_HOST_EXPR}, $this->dbuser`,
  );
}
