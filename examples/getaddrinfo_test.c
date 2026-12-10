#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <netdb.h>
#include <arpa/inet.h>

static int check_local_addresses(const char *host, int family, int flags,
                                 int expected_ipv4, int expected_ipv6) {
    struct addrinfo hints = {
        .ai_family = family, .ai_socktype = SOCK_STREAM, .ai_flags = flags,
    };
    struct addrinfo *results;
    int error = getaddrinfo(host, "80", &hints, &results);
    if (error) {
        printf("FAIL: local getaddrinfo: %s\n", gai_strerror(error));
        return 1;
    }

    int ipv4 = 0, ipv6 = 0, unexpected = 0;
    int wildcard = host == NULL && (flags & AI_PASSIVE);
    for (struct addrinfo *entry = results; entry; entry = entry->ai_next) {
        if (entry->ai_family == AF_INET) {
            const struct sockaddr_in *addr = (const struct sockaddr_in *)entry->ai_addr;
            if (ntohl(addr->sin_addr.s_addr) == (wildcard ? INADDR_ANY : INADDR_LOOPBACK))
                ipv4++;
            else
                unexpected++;
        } else if (entry->ai_family == AF_INET6) {
            const struct sockaddr_in6 *addr = (const struct sockaddr_in6 *)entry->ai_addr;
            if (wildcard ? IN6_IS_ADDR_UNSPECIFIED(&addr->sin6_addr) : IN6_IS_ADDR_LOOPBACK(&addr->sin6_addr))
                ipv6++;
            else
                unexpected++;
        } else {
            unexpected++;
        }
    }
    freeaddrinfo(results);
    if (ipv4 != expected_ipv4 || ipv6 != expected_ipv6 || unexpected) {
        printf("FAIL: local addresses for %s, family %d, flags %d: IPv4=%d IPv6=%d unexpected=%d\n",
               host ? host : "(null)", family, flags, ipv4, ipv6, unexpected);
        return 1;
    }
    return 0;
}

int main(void) {
    struct addrinfo hints, *res;
    char ipstr[INET_ADDRSTRLEN];

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    /* Test 1: numeric IP (should not trigger syscall) */
    int err = getaddrinfo("127.0.0.1", NULL, &hints, &res);
    if (err != 0) {
        printf("FAIL: numeric IP getaddrinfo: %s\n", gai_strerror(err));
        return 1;
    }
    struct sockaddr_in *addr = (struct sockaddr_in *)res->ai_addr;
    inet_ntop(AF_INET, &addr->sin_addr, ipstr, sizeof(ipstr));
    printf("OK: numeric IP resolved to %s\n", ipstr);
    freeaddrinfo(res);

    /* Test 2: NULL name (should return loopback) */
    err = getaddrinfo(NULL, "80", &hints, &res);
    if (err != 0) {
        printf("FAIL: NULL name getaddrinfo: %s\n", gai_strerror(err));
        return 1;
    }
    addr = (struct sockaddr_in *)res->ai_addr;
    inet_ntop(AF_INET, &addr->sin_addr, ipstr, sizeof(ipstr));
    printf("OK: NULL name resolved to %s\n", ipstr);
    freeaddrinfo(res);

    if (check_local_addresses("localhost", AF_UNSPEC, AI_ADDRCONFIG, 1, 1) ||
        check_local_addresses("localhost", AF_INET6, AI_PASSIVE, 0, 1) ||
        check_local_addresses(NULL, AF_UNSPEC, 0, 1, 1) ||
        check_local_addresses(NULL, AF_UNSPEC, AI_PASSIVE, 1, 1))
        return 1;
    printf("OK: local resolution respects address family and passive flags\n");

    /* Test 3: hostname (triggers syscall #140) */
    err = getaddrinfo("example.com", NULL, &hints, &res);
    if (err != 0) {
        printf("FAIL: hostname getaddrinfo: %s\n", gai_strerror(err));
        return 1;
    }
    addr = (struct sockaddr_in *)res->ai_addr;
    inet_ntop(AF_INET, &addr->sin_addr, ipstr, sizeof(ipstr));
    printf("OK: example.com resolved to %s\n", ipstr);
    freeaddrinfo(res);

    printf("ALL TESTS PASSED\n");
    return 0;
}
