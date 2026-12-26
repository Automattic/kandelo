/*
 * Use the lists and queues of <sys/queue.h> through the macros that glibc,
 * macOS, FreeBSD and NetBSD all define: insert at both ends and in the
 * middle, walk, remove, and concatenate.
 */

#include <sys/queue.h>

#include "../basic.h"

struct item
{
	int value;
	SLIST_ENTRY(item) slist;
	LIST_ENTRY(item) list;
	STAILQ_ENTRY(item) stailq;
	TAILQ_ENTRY(item) tailq;
};

SLIST_HEAD(slist, item);
LIST_HEAD(list, item);
STAILQ_HEAD(stailq, item);
TAILQ_HEAD(tailq, item);

static struct item items[4] = {{.value = 1}, {.value = 2}, {.value = 3}, {.value = 4}};

static void expect(const char* what, int got, int wanted)
{
	if ( got != wanted )
		errx(1, "%s: got %d, wanted %d", what, got, wanted);
}

/* The values in walking order, as decimal digits. */
#define DIGITS(result, KIND, head, field) do { \
	struct item* each; \
	result = 0; \
	KIND##_FOREACH(each, head, field) \
		result = result * 10 + each->value; \
} while ( 0 )

int main(void)
{
	int digits;

	struct slist slist = SLIST_HEAD_INITIALIZER(slist);
	expect("SLIST_EMPTY", SLIST_EMPTY(&slist), 1);
	SLIST_INSERT_HEAD(&slist, &items[2], slist);
	SLIST_INSERT_HEAD(&slist, &items[0], slist);
	SLIST_INSERT_AFTER(&items[0], &items[1], slist);
	DIGITS(digits, SLIST, &slist, slist);
	expect("SLIST insert", digits, 123);
	SLIST_REMOVE(&slist, &items[1], item, slist);
	SLIST_REMOVE_HEAD(&slist, slist);
	DIGITS(digits, SLIST, &slist, slist);
	expect("SLIST remove", digits, 3);

	struct list list;
	LIST_INIT(&list);
	LIST_INSERT_HEAD(&list, &items[1], list);
	LIST_INSERT_BEFORE(&items[1], &items[0], list);
	LIST_INSERT_AFTER(&items[1], &items[2], list);
	DIGITS(digits, LIST, &list, list);
	expect("LIST insert", digits, 123);
	LIST_REMOVE(&items[0], list);
	LIST_REMOVE(&items[2], list);
	DIGITS(digits, LIST, &list, list);
	expect("LIST remove", digits, 2);

	struct stailq stailq = STAILQ_HEAD_INITIALIZER(stailq);
	struct stailq other;
	STAILQ_INIT(&other);
	STAILQ_INSERT_TAIL(&stailq, &items[1], stailq);
	STAILQ_INSERT_HEAD(&stailq, &items[0], stailq);
	STAILQ_INSERT_TAIL(&other, &items[2], stailq);
	STAILQ_CONCAT(&stailq, &other);
	STAILQ_INSERT_TAIL(&stailq, &items[3], stailq);
	DIGITS(digits, STAILQ, &stailq, stailq);
	expect("STAILQ insert", digits, 1234);
	expect("STAILQ_CONCAT empties its source", STAILQ_EMPTY(&other), 1);
	STAILQ_REMOVE(&stailq, &items[3], item, stailq);
	STAILQ_REMOVE_HEAD(&stailq, stailq);
	STAILQ_INSERT_TAIL(&stailq, &items[0], stailq);
	DIGITS(digits, STAILQ, &stailq, stailq);
	expect("STAILQ remove", digits, 231);

	struct tailq tailq = TAILQ_HEAD_INITIALIZER(tailq);
	struct item* each;
	TAILQ_INSERT_TAIL(&tailq, &items[2], tailq);
	TAILQ_INSERT_HEAD(&tailq, &items[0], tailq);
	TAILQ_INSERT_BEFORE(&items[2], &items[1], tailq);
	TAILQ_INSERT_AFTER(&tailq, &items[2], &items[3], tailq);
	digits = 0;
	TAILQ_FOREACH_REVERSE(each, &tailq, tailq, tailq)
		digits = digits * 10 + each->value;
	expect("TAILQ_FOREACH_REVERSE", digits, 4321);
	expect("TAILQ_LAST", TAILQ_LAST(&tailq, tailq)->value, 4);
	TAILQ_REMOVE(&tailq, &items[1], tailq);
	TAILQ_REMOVE(&tailq, &items[3], tailq);
	expect("TAILQ_PREV", TAILQ_PREV(&items[2], tailq, tailq)->value, 1);
	DIGITS(digits, TAILQ, &tailq, tailq);
	expect("TAILQ remove", digits, 13);
	while ( (each = TAILQ_FIRST(&tailq)) )
		TAILQ_REMOVE(&tailq, each, tailq);
	expect("TAILQ_EMPTY", TAILQ_EMPTY(&tailq), 1);

	return 0;
}
