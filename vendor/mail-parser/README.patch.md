# mail-parser 0.11.5: bounded message nesting

Source: the published crates.io mail-parser 0.11.5 package, upstream commit
`67a53e3ded665d68d9fc66cb41d89b3ded559d0e`, registry checksum
`47785d444be4d32c1709171c6219a90f667c0ad0ffe68b4b179e794f31f4f9e8`.
Upstream sources, manifests, fixtures and Apache-2.0/MIT texts in `LICENSES/`
are retained. The registry installation marker `.cargo-ok` is omitted.

The core workspace uses `[patch.crates-io]` and excludes `vendor` from its
members, following the separate desktop workspace's convention. Desktop has
no mail-parser dependency and its lockfile is unchanged.

See [PATCHES.md](PATCHES.md) for the current limits and parser tests.
Only `src/parsers/message.rs` differs from upstream code.

Exact upstream-relative patch against the checksum-verified package.

```diff
--- var/tmp/maild-vendor.4GaFyHJ4/mail-parser-0.11.5/src/parsers/message.rs
+++ b/src/parsers/message.rs
@@ -16,6 +16,16 @@ use super::MessageStream;

 const MAX_NESTED_ENCODED: usize = 3;

+// MixViu: Match maild's MIME projection limits while building the tree.
+pub const MAX_MIME_DEPTH: usize = 32;
+pub const MAX_MIME_PARTS: usize = 1000;
+
+#[derive(Debug, Clone, Copy, PartialEq, Eq)]
+pub enum ParseError {
+    NoMessage,
+    MimeLimit,
+}
+
 #[derive(Debug, PartialEq, Default)]
 enum MimeType {
     MultipartMixed,
@@ -106,10 +116,25 @@ impl MessageParser {
     /// `Message` struct.
     ///
     /// This function never panics, a best-effort is made to parse the message and
-    /// if no headers are found None is returned.
+    /// None is returned if no message was found or a MIME limit was reached.
     ///
     pub fn parse<'x>(&self, raw_message: &'x (impl AsRef<[u8]> + ?Sized)) -> Option<Message<'x>> {
-        self.parse_(raw_message.as_ref(), MAX_NESTED_ENCODED, false)
+        self.parse_checked(raw_message).ok()
+    }
+
+    /// MixViu: Distinguish a MIME limit refusal from an unparseable message.
+    pub fn parse_checked<'x>(
+        &self,
+        raw_message: &'x (impl AsRef<[u8]> + ?Sized),
+    ) -> Result<Message<'x>, ParseError> {
+        let mut remaining_parts = MAX_MIME_PARTS;
+        self.parse_(
+            raw_message.as_ref(),
+            MAX_NESTED_ENCODED,
+            false,
+            0,
+            &mut remaining_parts,
+        )
     }

     /// Parses a byte slice containing the RFC5322 raw message and returns a
@@ -118,7 +143,9 @@ impl MessageParser {
         &self,
         raw_message: &'x (impl AsRef<[u8]> + ?Sized),
     ) -> Option<Message<'x>> {
-        self.parse_(raw_message.as_ref(), MAX_NESTED_ENCODED, true)
+        let mut remaining_parts = 0;
+        self.parse_(raw_message.as_ref(), 0, true, 0, &mut remaining_parts)
+            .ok()
     }

     fn parse_<'x>(
@@ -126,7 +153,9 @@ impl MessageParser {
         raw_message: &'x [u8],
         depth: usize,
         skip_body: bool,
-    ) -> Option<Message<'x>> {
+        nesting: usize,
+        remaining_parts: &mut usize,
+    ) -> Result<Message<'x>, ParseError> {
         let mut stream = MessageStream::new(raw_message);

         let mut message = Message::new();
@@ -147,6 +176,10 @@ impl MessageParser {
                 break;
             }

+            // MixViu: Reserve before allocating any part or indexing it.
+            *remaining_parts = remaining_parts
+                .checked_sub(1)
+                .ok_or(ParseError::MimeLimit)?;
             state.parts += 1;
             state.sub_part_ids.push(message.parts.len() as u32);

@@ -156,11 +189,15 @@ impl MessageParser {

             let (is_multipart, mut is_inline, mut is_text, mut mime_type) =
                 mime_type(content_type, &state.mime_type);
+            let part_depth = nesting + state_stack.len() + 1;

             if is_multipart
                 && let Some(mime_boundary) = content_type.and_then(|f| f.attribute("boundary"))
             {
                 if stream.seek_next_part(mime_boundary.as_bytes()) {
+                    if part_depth >= MAX_MIME_DEPTH || *remaining_parts == 0 {
+                        return Err(ParseError::MimeLimit);
+                    }
                     let part_id = message.parts.len();
                     let new_state = MessageParserState {
                         in_alternative: state.in_alternative
@@ -194,6 +231,13 @@ impl MessageParser {
                 }
             }

+            // MixViu: Apply the same limits before entering an embedded message,
+            // whether it uses a stack frame or a recursive decoded parse.
+            if mime_type == MimeType::Message
+                && (part_depth >= MAX_MIME_DEPTH || *remaining_parts == 0)
+            {
+                return Err(ParseError::MimeLimit);
+            }
             let (mut encoding, decode_fnc): (Encoding, DecodeFnc<'_>) = match part_headers
                 .header_value(&HeaderName::ContentTransferEncoding)
             {
@@ -354,8 +398,14 @@ impl MessageParser {
                 message.attachments.push(message.parts.len() as u32);

                 if depth != 0 {
-                    if let Some(nested_message) = self.parse_(bytes.as_ref(), depth - 1, false) {
-                        PartType::Message(Message {
+                    match self.parse_(
+                        bytes.as_ref(),
+                        depth - 1,
+                        false,
+                        part_depth,
+                        remaining_parts,
+                    ) {
+                        Ok(nested_message) => PartType::Message(Message {
                             html_body: nested_message.html_body,
                             text_body: nested_message.text_body,
                             attachments: nested_message.attachments,
@@ -365,10 +415,12 @@ impl MessageParser {
                                 .map(|p| p.into_owned())
                                 .collect(),
                             raw_message: bytes.into_owned().into(),
-                        })
-                    } else {
-                        is_encoding_problem = true;
-                        PartType::Binary(bytes)
+                        }),
+                        Err(ParseError::NoMessage) => {
+                            is_encoding_problem = true;
+                            PartType::Binary(bytes)
+                        }
+                        Err(error) => return Err(error),
                     }
                 } else {
                     is_encoding_problem = true;
@@ -550,21 +602,31 @@ impl MessageParser {

         if !message.is_empty() {
             message.parts[0].offset_end = message.raw_message.len() as u32;
-            Some(message)
+            Ok(message)
         } else if !part_headers.is_empty() {
             // Message without a body
+            if !skip_body {
+                *remaining_parts = remaining_parts
+                    .checked_sub(1)
+                    .ok_or(ParseError::MimeLimit)?;
+            }
             message.parts.push(MessagePart {
                 headers: part_headers,
                 encoding: Encoding::None,
                 is_encoding_problem: true,
                 body: PartType::Text("".into()),
                 offset_header: 0,
-                offset_body: message.raw_message.len() as u32,
+                // MixViu: Retain the header/body boundary for header-only fetches.
+                offset_body: if skip_body && state.offset_body != 0 {
+                    state.offset_body as u32
+                } else {
+                    message.raw_message.len() as u32
+                },
                 offset_end: message.raw_message.len() as u32,
             });
-            Some(message)
+            Ok(message)
         } else {
-            None
+            Err(ParseError::NoMessage)
         }
     }
 }
```
