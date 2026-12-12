# smtp

Send-mail client: `send_mail(addr, helo, from, to, subject, body)` (EHLO/MAIL/RCPT/DATA/QUIT, plain SMTP, no TLS/auth), plus `build_message`/`reply_code` helpers. Tested with unit fixtures; no live SMTP server was available on the build host (mock dialogue not run end-to-end).
