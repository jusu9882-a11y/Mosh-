#include "mosh.h"
#include "mosh_string.h"

#include <cassert>
#include <cstdint>
#include <cstring>

int main() {
    MoshRuntime *runtime = mosh_runtime_new();
    assert(runtime != nullptr);

    const std::uint8_t utf8[] = {'M', 'o', 's', 'h', ' ', 0xF0, 0x9F, 0xA6, 0x80};
    MoshString original;
    MoshString cloned;
    assert(mosh_string_new(utf8, sizeof(utf8), &original) == 0);
    assert(mosh_string_len(&original) == sizeof(utf8));
    assert(std::memcmp(mosh_string_data(&original), utf8, sizeof(utf8)) == 0);
    assert(mosh_string_clone(&original, &cloned) == 0);
    const std::uint8_t suffix_bytes[] = {' ', 0xF0, 0x9F, 0xA6, 0x80};
    MoshString suffix;
    MoshString joined;
    assert(mosh_string_new(suffix_bytes, sizeof(suffix_bytes), &suffix) == 0);
    assert(mosh_string_concat(&original, &suffix, &joined) == 0);
    assert(mosh_string_concat(&original, &suffix, &original) == 1);
    assert(mosh_string_equal(&original, &cloned) == 1);
    assert(mosh_string_equal(&original, &suffix) == 0);
    assert(mosh_string_len(&joined) == sizeof(utf8) + sizeof(suffix_bytes));
    mosh_string_drop(&joined);
    mosh_string_drop(&suffix);
    mosh_string_drop(&original);
    assert(mosh_string_len(&cloned) == sizeof(utf8));
    mosh_string_drop(&cloned);

    char *result = mosh_runtime_eval(runtime, "let answer = 6 * 7\nanswer\n");
    assert(result != nullptr);
    assert(std::strstr(result, "\"ok\":true") != nullptr);
    assert(std::strstr(result, "\"value\":\"42\"") != nullptr);
    mosh_string_free(result);

    mosh_runtime_free(runtime);
    return 0;
}
