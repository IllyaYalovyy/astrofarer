# Archive fixtures

The ZIP, TGZ and 7z fixtures were made by Info-ZIP, GNU tar and 7-Zip.

The RAR fixtures were made by WinRAR and come from the test suite of
[libarchive](https://github.com/libarchive/libarchive) 3.8.1, decoded from
`libarchive/test/*.rar.uu`:

| Fixture | libarchive test file |
| --- | --- |
| `fixture.rar` | `test_read_format_rar.rar` |
| `fixture-encrypted.rar` | `test_read_format_rar_encryption_data.rar` |
| `fixture-rar4-compressed.rar` | `test_read_format_rar_multi_lzss_blocks.rar` |
| `fixture-rar5.rar` | `test_read_format_rar5_compressed.rar` |
| `fixture-rar5-blake2.rar` | `test_read_format_rar5_blake2.rar` |
| `fixture-rar5-encrypted.rar` | `test_read_format_rar5_encrypted.rar` |
| `fixture-rar5-links.rar` | `test_read_format_rar5_unicode.rar` |

They are distributed under libarchive's licence:

```text
Copyright (c) 2003-2018 <author(s)>
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer
   in this position and unchanged.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR(S) ``AS IS'' AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.
IN NO EVENT SHALL THE AUTHOR(S) BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT
NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```
