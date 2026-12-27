# W3C SHACL test suite (vendored subset)

This directory holds an unmodified subset of the W3C SHACL test suite: the SHACL Core and the
SHACL-SPARQL tests. It is used only by tests: `crates/chronograph-core/tests/shacl_w3c.rs`. Nothing
in it is compiled into Chronograph or shipped in a wheel.

| Directory | Source | Commit |
|---|---|---|
| `core` | `data-shapes-test-suite/tests/core` of <https://github.com/w3c/data-shapes> | `81ce3541fe862689146945a6b65abb50f60f2b00` (2026-12-23) |
| `sparql` | `data-shapes-test-suite/tests/sparql` of <https://github.com/w3c/data-shapes> | the same |

`scripts/vendor_w3c_shacl.py` copied the directories byte for byte (`.gitattributes` keeps the line
endings). Nothing was changed.

## License

The data-shapes repository states that "All documents in this Repository are licensed by
contributors under the W3C Software and Document License". A subset of a test suite is a
derivative work, so passing these tests is not a claim of conformance to a W3C specification. The
name of W3C and its logos are not used to endorse or promote Chronograph.

SHACL test suite: https://github.com/w3c/data-shapes. Copyright © 2017–2026 World Wide Web
Consortium. All Rights Reserved. This work is distributed under the W3C® Software and Document
License [1] in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied
warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.

[1] https://www.w3.org/Consortium/Legal/copyright-software

### W3C Software and Document License (2023 version)

Source: <https://www.w3.org/copyright/software-license-2023/>

This work is being provided by the copyright holders under the following license.

By obtaining and/or copying this work, you (the licensee) agree that you have read, understood,
and will comply with the following terms and conditions.

Permission to copy, modify, and distribute this work, with or without modification, for any
purpose and without fee or royalty is hereby granted, provided that you include the following on
ALL copies of the work or portions thereof, including modifications:

- The full text of this NOTICE in a location viewable to users of the redistributed or derivative
  work.
- Any pre-existing intellectual property disclaimers, notices, or terms and conditions. If none
  exist, the W3C software and document short notice should be included.
- Notice of any changes or modifications, through a copyright statement on the new code or
  document such as "This software or document includes material copied from or derived from
  [title and URI of the W3C document]. Copyright © [$year-of-document] World Wide Web Consortium.
  https://www.w3.org/copyright/software-license-2023/"

THIS WORK IS PROVIDED "AS IS," AND COPYRIGHT HOLDERS MAKE NO REPRESENTATIONS OR WARRANTIES,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO, WARRANTIES OF MERCHANTABILITY OR FITNESS FOR
ANY PARTICULAR PURPOSE OR THAT THE USE OF THE SOFTWARE OR DOCUMENT WILL NOT INFRINGE ANY THIRD
PARTY PATENTS, COPYRIGHTS, TRADEMARKS OR OTHER RIGHTS.

COPYRIGHT HOLDERS WILL NOT BE LIABLE FOR ANY DIRECT, INDIRECT, SPECIAL OR CONSEQUENTIAL DAMAGES
ARISING OUT OF ANY USE OF THE SOFTWARE OR DOCUMENT.

The name and trademarks of copyright holders may NOT be used in advertising or publicity
pertaining to the work without specific, written prior permission. Title to copyright in this
work will at all times remain with copyright holders.
