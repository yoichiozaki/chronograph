# W3C RDF test suites (vendored subset)

This directory holds an unmodified subset of two W3C test suites. It is used only by tests:
`crates/chronograph-core/tests/rdf_w3c.rs` and `tests/python/test_rdf.py`. Nothing in it is
compiled into Chronograph or shipped in a wheel.

| Directory | Source | Commit |
|---|---|---|
| `rdf-tests/rdf/rdf11/{rdf-n-triples,rdf-n-quads,rdf-turtle,rdf-trig,rdf-xml}`, `rdf-tests/rdf/rdf12/{rdf-n-triples,rdf-n-quads,rdf-turtle,rdf-trig,rdf-xml}` | <https://github.com/w3c/rdf-tests> | `d50a26826f57e04c356d5c30f47fc03125d2a370` (2026-12-21) |
| `rdf-canon/tests` | <https://github.com/w3c/rdf-canon> | `5ffaaa13c0e19a2a2f9e60d0ecd9efaf3edab633` (2026-11-14) |

`scripts/vendor_w3c_rdf.py` copied the manifests and the files they name as test actions and
results, byte for byte (`.gitattributes` keeps their line endings). Nothing was changed.

## Licenses

The manifests state that the tests are "Distributed under both the W3C Test Suite License and the
W3C 3-clause BSD License". The rdf-tests repository refers to
[Licenses for W3C test suites](https://www.w3.org/copyright/test-suites-licenses/), and the
rdf-canon repository states that "All documents in this Repository are licensed by contributors
under the W3C Software and Document License".

The two test suite licenses cover mutually exclusive uses. Chronograph uses these tests for
software development under the **W3C 3-clause BSD License**. A subset of a test suite is a
derivative work, so passing these tests is not a claim of conformance to a W3C specification. The
name of W3C and its logos are not used to endorse or promote Chronograph.

Copyright © World Wide Web Consortium (W3C®) and the contributors to the test suites. Files that
carry their own notice keep it unchanged. For example, the `*subm*` tests, taken from the Turtle
submission, say "Copyright World Wide Web Consortium, (Massachusetts Institute of Technology,
Institut National de Recherche en Informatique et en Automatique, Keio University). All Rights
Reserved."

RDF Dataset Canonicalization tests: https://github.com/w3c/rdf-canon. Copyright © 2022–2026
World Wide Web Consortium. All Rights Reserved. This work is distributed under the W3C® Software
and Document License [1] in the hope that it will be useful, but WITHOUT ANY WARRANTY; without
even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.

[1] https://www.w3.org/Consortium/Legal/copyright-software

### W3C 3-clause BSD License

Source: <https://www.w3.org/copyright/3-clause-bsd-license-2008/>

Redistribution and use in source and binary forms, with or without modification, are permitted
provided that the following conditions are met:

- Redistributions of works must retain the original copyright notice, this list of conditions and
  the following disclaimer.
- Redistributions in binary form must reproduce the original copyright notice, this list of
  conditions and the following disclaimer in the documentation and/or other materials provided
  with the distribution.
- Neither the name of W3C nor the names of its contributors may be used to endorse or promote
  products derived from this work without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND
FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR
CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER
IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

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
