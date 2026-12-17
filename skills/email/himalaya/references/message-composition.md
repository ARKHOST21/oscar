# Message Composition with MML (MIME Meta Language)

Himalaya uses MML for composing emails. MML is a simple XML-based syntax that compiles to MIME messages.

## Basic Message Structure

An email message is a list of **headers** followed by a **body**, separated by a blank line:

```
From: sender@example.com
To: recipient@example.com
Subject: Hello World

This is the message body.
```

## Headers

Common headers:

- `From`: Sender address
- `To`: Primary recipient(s)
- `Cc`: Carbon copy recipients
- `Bcc`: Blind carbon copy recipients
- `Subject`: Message subject
- `Reply-To`: Address for replies (if different from From)
- `In-Reply-To`: Message ID being replied to

### Address Formats

```
To: user@example.com
To: John Doe <john@example.com>
To: "John Doe" <john@example.com>
To: user1@example.com, user2@example.com, "Jane" <jane@example.com>
```

## Plain Text Body

Simple plain text email:

```
From: alice@localhost
To: bob@localhost
Subject: Plain Text Example

Hello, this is a plain text email.
No special formatting needed.

Best,
Alice
```

## MML for Rich Emails

### Multipart Messages

Alternative text/html parts:

```
From: alice@localhost
To: bob@localhost
Subject: Multipart Example

<#multipart type=alternative>
This is the plain text version.
<#part type=text/html>
<html><body><h1>This is the HTML version</h1></body></html>
<#/multipart>
```

### Attachments

Attach a file:

```
From: alice@localhost
To: bob@localhost
Subject: With Attachment

Here is the document you requested.

<#part filename=/path/to/document.pdf><#/part>
```

Attachment with custom name:

```
<#part filename=/path/to/file.pdf name=report.pdf><#/part>
```

Multiple attachments:

```
<#part filename=/path/to/doc1.pdf><#/part>
<#part filename=/path/to/doc2.pdf><#/part>
```

### Inline Images

Embed an image inline:

```
From: alice@localhost
To: bob@localhost
Subject: Inline Image

<#multipart type=related>
<#part type=text/html>
<html><body>
<p>Check out this image:</p>
<img src="cid:image1">
</body></html>
<#part disposition=inline id=image1 filename=/path/to/image.png><#/part>
<#/multipart>
```

### Mixed Content (Text + Attachments)

```
From: alice@localhost
To: bob@localhost
Subject: Mixed Content

<#multipart type=mixed>
<#part type=text/plain>
Please find the attached files.

Best,
Alice
<#part filename=/path/to/file1.pdf><#/part>
<#part filename=/path/to/file2.zip><#/part>
<#/multipart>
```

## MML Tag Reference

### `<#multipart>`

Groups multiple parts together.

- `type=alternative`: Different representations of same content
- `type=mixed`: Independent parts (text + attachments)
- `type=related`: Parts that reference each other (HTML + images)

### `<#part>`

Defines a message part.

- `type=<mime-type>`: Content type (e.g., `text/html`, `application/pdf`)
- `filename=<path>`: File to attach
- `name=<name>`: Display name for attachment
- `disposition=inline`: Display inline instead of as attachment
- `id=<cid>`: Content ID for referencing in HTML

## Composing Through Oscar

Oscar's shell has no terminal, so a command that opens `$EDITOR` would hang
(in version 1, `message write`, `reply` and `forward` without piped input).
Write the message as a file, show it to the user, and send it from the file
after approval.

Version 2 builds a plain message from flags and sends a finished file:

```bash
himalaya message reply 42 --body-file drafts/reply-42.txt > drafts/reply-42.eml
himalaya message compose --to recipient@example.com --subject "Quick message" \
  --body-file drafts/new.txt > drafts/new.eml
# show the draft, get approval, then:
himalaya message send < drafts/reply-42.eml
```

Version 2 does not read MML itself: for HTML parts or inline images, a
standalone composer such as `mml` turns the MML file into the message that
`himalaya message send` reads. Check that it is installed and see its
`--help`.

Version 1 compiles MML in its templates:

```bash
himalaya template write > drafts/new.eml          # empty template with your From header
himalaya template reply 42 > drafts/reply-42.eml  # headers and quoted original
himalaya template forward 42 > drafts/fwd-42.eml
# edit the file (edit_file), get approval, then:
himalaya template send < drafts/reply-42.eml
```

In version 1, headers can also be prefilled (see `himalaya template write --help`):

```bash
himalaya template write -H "To:recipient@example.com" -H "Subject:Quick Message"
```

In version 1, the interactive commands (`himalaya message write`, `message
reply 42 --all`, `message forward 42`) remain available to the user in their
own terminal.

## Tips

- Attachments use absolute paths (`<#part filename=/home/me/report.pdf>`);
  check that each file exists before sending.
- Version 1 compiles MML parts to MIME when sending; version 2 needs the
  composer above.
- In version 2, `himalaya message read --raw <id>` shows the raw MIME
  structure of a received email (there is no `message export`).
