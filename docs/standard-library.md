# Mosh standard library

The standard library is accessed through the built-in \`std\` namespace. These modules are available in the interpreter unless a function reports a platform or operating-system error.

## Strings — \`std.strings\`

- \`upper(text)\`, \`lower(text)\`
- \`trim(text)\`, \`trim_start(text)\`, \`trim_end(text)\`
- \`contains(text, part)\`, \`starts_with(text, prefix)\`, \`ends_with(text, suffix)\`
- \`replace(text, from, to)\`
- \`split(text, separator)\`, \`join(strings, separator)\`

## Collections — \`std.collections\`

- \`len(collection)\`
- \`push(list, value)\`, \`pop(list)\`
- \`keys(dictionary)\`, \`values(dictionary)\`, \`has_key(dictionary, key)\`, \`remove(dictionary, key)\`
- \`sorted(list)\`, \`reverse(list)\`
- \`range(start, end)\`, \`sum(numbers)\`

Collection operations preserve the collection's element and key/value type constraints enforced by Mosh's static checker.

## Mathematics — \`std.math\`

- \`abs(number)\`, \`sqrt(number)\`
- \`floor(number)\`, \`ceil(number)\`, \`round(number)\`
- \`pow(base, exponent)\`, \`min(a, b)\`, \`max(a, b)\`

Operations that cannot produce a valid finite result report a runtime error.

## Statistics — \`std.stats\`

- \`mean(numbers)\`
- \`median(numbers)\`
- \`variance(numbers)\`
- \`standard_deviation(numbers)\`

Each function accepts one non-empty list or tuple containing only finite integers and floats. Variance and standard deviation use the population definition (divide by N).

## JSON — \`std.json\`

- \`encode(value)\` / \`stringify(value)\` return a JSON string.
- \`decode(text)\` / \`parse(text)\` parse a JSON string into Mosh values.

Unsupported values and malformed JSON produce errors rather than silently changing data.

## Time — \`std.time\`

- \`now()\` returns a UTC timestamp string.
- \`unix_seconds()\`, \`unix_millis()\` return Unix timestamps.
- \`sleep_ms(milliseconds)\` pauses the current interpreter thread; accepted range is 0–60,000 ms.

## Environment — \`std.env\`

- \`get(name)\` returns a string or \`nil\`; \`get(name, default)\` returns the supplied default when missing.
- \`has(name)\` checks whether a variable exists.
- \`args()\` returns command-line arguments excluding the executable name.
- \`current_exe()\` returns the host executable path.

Environment access reflects the host process. Do not place secrets in environment variables when running untrusted Mosh programs.

## Paths — \`std.paths\`

- \`join(left, right)\`
- \`file_name(path)\`, \`extension(path)\`, \`stem(path)\`, \`parent(path)\`
- \`is_absolute(path)\`, \`is_file(path)\`, \`is_dir(path)\`

Path interpretation follows the host operating system.

## Files — \`std.files\`

- \`read_text(path)\`
- \`write_text(path, text)\`, \`append_text(path, text)\`
- \`exists(path)\`, \`is_file(path)\`, \`is_dir(path)\`
- \`file_size(path)\`, \`create_dir(path)\`, \`list_dir(path)\`

File operations are confined to the interpreter's configured filesystem root. Paths must be non-empty relative paths and cannot traverse above that root. Symlinks resolving outside the root are rejected. The CLI defaults the root to its working directory; embedding applications can select a narrower root with `Interpreter::with_fs_root(path)`. Text reads require valid UTF-8.

## Availability and security

Filesystem operations and module imports are confined to the configured filesystem root. This does not isolate programs from unrelated host capabilities such as environment variables or network access. The standard library does not yet provide asynchronous I/O, a portable permission model, binary file APIs, or a stable cross-platform file-handle abstraction.


## Networking — \`net\`

- \`dns.resolve(host, port)\` resolves a host and returns a sorted list of socket-address strings.
- \`tcp.request(address, request_text, timeout_ms)\` opens a TCP connection, sends UTF-8 request text, shuts down the write side, and reads the peer's response.

TCP timeouts must be between 1 and 60,000 milliseconds. Responses are limited to 8 MiB and must be valid UTF-8. This is synchronous blocking I/O.

## HTTP — \`web.http\`

- \`get(url)\` performs an HTTP GET with a default 10-second timeout.
- \`get(url, timeout_ms)\` allows an explicit timeout from 1 to 60,000 milliseconds.

The result is a dictionary with \`status\` (integer), \`headers\` (dictionary with lowercase header names), and \`body\` (UTF-8 string). The current transport supports HTTP/1.0 and HTTP/1.1 over HTTP and HTTPS. HTTPS uses Rustls with the WebPKI root certificate set and validates server certificates and names. Redirects, compression, and asynchronous requests are not yet implemented. Chunked transfer encoding and Content-Length framing are validated, conflicting or duplicate framing headers are rejected, and response data is subject to an 8 MiB safety limit. Network calls use the host process's network permissions and are not restricted by the filesystem root.
