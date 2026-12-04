# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.2.x` | Yes |
| `< 0.2.0` | No (upgrade to latest) |

## Built-In Security Architecture

- **Token-Authenticated TCP IPC**: `darwinite` generates a 32-byte cryptographically random hex token at `%USERPROFILE%\.darwinite\ipc\auth.token` and wraps every TCP request in `GuestEnvelope { token, command }`, verified in constant time by `darwinited`.
- **Strict Guest Input Sanitization**: `darwinited` rejects `OpenApp` arguments starting with `-`, `..`, or disallowed characters, and validates `OpenPath` targets against null bytes, control characters, `..` traversal, and symlink escapes outside `~/Windows` or `$HOME`.
- **WSM Security Shield**: `darwinite-gui` monitors whether WSM's unauthenticated `127.0.0.1:17421` (`wsmd.exe`) API is exposed and provides one-click **Stop WSM When Idle** and **Lock Down IPC Permissions** (`icacls` NTFS ACL restriction).

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.  
Report vulnerabilities privately to **JOJIN JOHN** at **[jojinn1709@gmail.com](mailto:jojinn1709@gmail.com)** with steps to reproduce. You will receive a response as soon as possible.
