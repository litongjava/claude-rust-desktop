---
name: Validate Lark credentials before saving
description: Reject a bad Feishu or Lark app secret during login without overwriting the saved account.
---

## Symptom

Login appeared to succeed, but starting the listener later reported an invalid app secret.

## Cause

Login wrote the supplied credentials without checking them. An existing token cached for the same app ID is not proof that a replacement secret works either.

## Fix

Request a fresh tenant access token from the selected platform and save the account only after receiving a successful response with a nonblank token. On rejection, keep the provider error code, omit the secret and leave existing state unchanged.

## Verification

The `login_requires_a_fresh_token_before_writing_state` test exercises a platform rejection, malformed success responses, a valid login and an invalid replacement after a token has been cached. It checks that the first failure creates no state file and a failed replacement does not change the saved file.

A production CLI login succeeded and a subsequent intentionally invalid replacement returned platform code 10014 and exit status 1 without changing the account record. Its localized `dcl im run` hint refers to previously configured accounts, not the failed login.
