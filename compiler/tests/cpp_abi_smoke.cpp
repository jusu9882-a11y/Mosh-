#include "mosh.h"

#include <cassert>
#include <cstring>

int main() {
    MoshRuntime *runtime = mosh_runtime_new();
    assert(runtime != nullptr);

    char *result = mosh_runtime_eval(runtime, "let answer = 6 * 7\nanswer\n");
    assert(result != nullptr);
    assert(std::strstr(result, "\\"ok\\":true") != nullptr);
    assert(std::strstr(result, "\\"value\\":\\"42\\"") != nullptr);
    mosh_string_free(result);

    mosh_runtime_free(runtime);
    return 0;
}
