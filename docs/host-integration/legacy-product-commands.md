# Retired product commands

The headless `receipts` binary recognizes four case-sensitive compatibility
commands.

- `receipts PRODUCT_LOGIN`
- `receipts PRODUCT_LOGOUT`
- `receipts PRODUCT_ENTITLEMENT_STATUS`
- `receipts UPGRADE_INFO`

The first argument selects the command. The binary discards any following
operands and leaves stdin unread. Each command exits with status 0, empty
stderr, and one JSON object followed by a newline. Only the `operation`
field varies.

```json
{"protocol_version":1,"operation":"PRODUCT_LOGIN","status":"RETIRED","reason":"PUBLIC_SOURCE_CAPABILITIES","provider_setup":"Configure provider credentials locally; provider authorization and policy still apply."}
```

These replies are informational. They leave historical installation data,
project State, and provider credentials intact. Provider setup remains local.
The reply reports no provider connection or authorization status.

The headless compatibility path requires no project or plugin handshake.
Functional commands retain their own admission requirements.
