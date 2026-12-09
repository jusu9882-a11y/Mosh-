#include "mosh.h"

#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>

int main(void) {
    MoshRuntime *runtime = mosh_runtime_new();
    assert(runtime != NULL);

    char *version = mosh_runtime_version();
    assert(version != NULL);
    assert(version[0] != '\0');
    mosh_string_free(version);

    const char source[] = "let answer = 40 + 2\nanswer\n";
    char *result = mosh_runtime_eval(runtime, source);
    assert(result != NULL);
    assert(strstr(result, "\\"ok\\":true") != NULL);
    assert(strstr(result, "\\"value\\":\\"42\\"") != NULL);
    mosh_string_free(result);

    result = mosh_runtime_eval(runtime, NULL);
    assert(result != NULL);
    assert(strstr(result, "source pointer is null") != NULL);
    mosh_string_free(result);

    assert(!mosh_runtime_submit_camera_frame(
        runtime, 1, 1, 0, 0, 1, 1, NULL, 1
    ));

    mosh_runtime_free(runtime);
    mosh_runtime_free(NULL);
    puts("Mosh C ABI smoke test passed");
    return 0;
}
