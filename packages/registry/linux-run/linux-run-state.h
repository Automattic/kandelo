// SPDX-License-Identifier: GPL-2.0-or-later
#ifndef KANDELO_LINUX_RUN_STATE_H
#define KANDELO_LINUX_RUN_STATE_H

#include <stddef.h>

#define LR_DISTRO_NAME_BYTES 32
#define LR_MAX_SHARED_PATHS 16

struct user_state {
	char *config;
	char *data;
	char *cache;
	int consent;
	char distro[LR_DISTRO_NAME_BYTES + 1];
	char *shares[LR_MAX_SHARED_PATHS];
	size_t shared_count;
};

int valid_distro_name(const char *name);
int load_user_state(struct user_state *state);
void free_user_state(struct user_state *state);
int set_user_option(const struct user_state *state, const char *key, const char *value);
int set_default_distro(const struct user_state *state, const char *distro);
int refresh_default_distro(const struct user_state *state);
int wrappers_match(const struct user_state *state, const char *distro, const char *stamp);
int install_wrappers(const struct user_state *state, const char *distro, const char *stamp,
    const char *programs, size_t length);

#endif
