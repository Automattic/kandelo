--TEST--
Bug #78775: TLS issues from HTTP request affecting other encrypted connections
--EXTENSIONS--
curl
openssl
--SKIPIF--
<?php if (!function_exists('proc_open')) die('skip no proc_open'); ?>
--FILE--
<?php

$cert = __DIR__ . '/curl_setopt_ssl_servercert.pem';
$unrelatedCA = __DIR__ . '/curl_setopt_ssl_clientcert.pem';
$key = __DIR__ . '/curl_setopt_ssl_serverkey.pem';

$listenerCode = <<<'CODE'
    $context = stream_context_create(['ssl' => [
        'local_cert' => %s,
        'local_pk' => %s,
    ]]);
    $server = stream_socket_server('tls://127.0.0.1:0', $errno, $error,
        STREAM_SERVER_BIND | STREAM_SERVER_LISTEN, $context);
CODE;

$trustedCode = $listenerCode . <<<'CODE'

    phpt_notify_server_start($server);

    $connection = stream_socket_accept($server, 10);
    if ($connection === false) {
        throw new RuntimeException('The trusted TLS connection did not open');
    }
    stream_set_timeout($connection, 10);
    while (($line = fgets($connection)) !== false && $line !== "\n") {
    }
    fwrite($connection, "HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n");
    fclose($connection);
    fclose($server);
CODE;

$untrustedCode = $listenerCode . <<<'CODE'

    phpt_notify('server', '{{ ADDR }},' . stream_socket_get_name($server, false));
    $rejected = @stream_socket_accept($server, 10);
    if (is_resource($rejected)) {
        throw new RuntimeException('The untrusted TLS connection opened');
    }
    fclose($server);
CODE;

$clientCode = <<<'CODE'
    [$trusted, $untrusted] = explode(',', '{{ ADDR }}');
    $context = stream_context_create(['ssl' => [
        'cafile' => %s,
        'peer_name' => 'servername',
    ]]);
    $socket = stream_socket_client("tls://$trusted", $errno, $error, 10,
        STREAM_CLIENT_CONNECT, $context);
    var_dump($socket);
    stream_set_timeout($socket, 10);

    [$untrustedHost, $untrustedPort] = explode(':', $untrusted);
    $curl = curl_init("https://servername:$untrustedPort/");
    curl_setopt_array($curl, [
        CURLOPT_RETURNTRANSFER => true,
        CURLOPT_SSL_VERIFYPEER => true,
        CURLOPT_SSL_VERIFYHOST => 2,
        CURLOPT_RESOLVE => ["servername:$untrustedPort:$untrustedHost"],
        CURLOPT_TIMEOUT => 10,
        CURLOPT_CAINFO => %s,
        CURLOPT_NOPROXY => '*',
    ]);
    var_dump(curl_exec($curl));
    if (curl_errno($curl) !== CURLE_SSL_CACERT) {
        var_dump(curl_errno($curl), curl_error($curl));
    }
    var_dump(curl_errno($curl) === CURLE_SSL_CACERT);

    fwrite($socket, "GET / HTTP/1.0\n\n");
    var_dump(fread($socket, 8));
    fclose($socket);
CODE;

require __DIR__ . '/../../openssl/tests/ServerClientTestCase.inc';
ServerClientTestCase::getInstance()->run(
    sprintf($clientCode, var_export($cert, true), var_export($unrelatedCA, true)),
    [
        'trusted' => sprintf($trustedCode, var_export($cert, true), var_export($key, true)),
        'untrusted' => sprintf($untrustedCode, var_export($cert, true), var_export($key, true)),
    ]
);
?>
--EXPECTF--
resource(%d) of type (stream)
bool(false)
bool(true)
string(8) "HTTP/1.0"
