# Resume extraction

The server reads each uploaded PDF or DOCX in an isolated child process of its own binary
(ADR 0016 A1). Nothing is configured, and the isolation cannot be turned off.

## Host requirement

Resume extraction needs Linux with **Landlock ABI 3**: kernel 6.2 or later, with Landlock
enabled (`landlock` in the kernel's list of security modules, `/sys/kernel/security/lsm`).
A container uses the kernel of its host, so the requirement applies to the host.

On any other host, including other operating systems, **every extraction is refused**. No
document is read without isolation.

## How an operator sees a refusal

The server logs this at `ERROR` level, with no document content, and retries the job:

```text
the extraction process cannot run on this host
```

The parse gets no failure code, because the document is not at fault, so it stays `pending`
while the host cannot run the child. The job keeps retrying, at most 15 minutes apart, and the
waiting parses continue once the host is fixed. The same holds while object storage is down.

## Limits of one extraction

30 seconds of wall-clock time, 35 seconds of processor time, 512 MiB of address space, and
50 MiB of expanded content. A document past a limit fails as `too_large`.
