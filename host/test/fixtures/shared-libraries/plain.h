/* A library built as on other systems, with no option of Kandelo's. */
extern int plain_counter;
extern int plain_counter_alias;
extern int *plain_where;
extern const char *plain_names[3];
int plain_bump(void);
int *plain_address(void);
int plain_double(int);
int (*plain_double_address(void))(int);
extern int plain_events;
/* What the second library's constructor got from plain_double. */
extern int plain_early;
int plain_jump(int);
/* Read through a distance stored in the library's data. */
int plain_near(void);
