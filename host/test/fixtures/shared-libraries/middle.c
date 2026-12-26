int deep_value(void);
int middle_calls;
int middle_value(void) { return ++middle_calls + deep_value(); }
