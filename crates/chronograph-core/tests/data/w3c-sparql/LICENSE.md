# W3C SPARQL 1.0, 1.1 and 1.2 test suites (vendored subset)

This directory holds an unmodified subset of the SPARQL 1.0, 1.1 and 1.2 tests of the W3C rdf-tests
repository. It is used only by tests: `crates/chronograph-core/tests/sparql_w3c.rs` and
`tests/python/test_sparql.py`. Nothing in it is compiled into Chronograph or shipped in a wheel.

| Directory | Source | Commit |
|---|---|---|
| `sparql10` (all 29 directories) | <https://github.com/w3c/rdf-tests> (`sparql/sparql10`) | `d50a26826f57e04c356d5c30f47fc03125d2a370` (2026-12-21) |
| `sparql11/{aggregates,bind,bindings,cast,construct,csv-tsv-res,exists,functions,grouping,json-res,negation,project-expression,property-path,subquery,syntax-fed,syntax-query,syntax-update-1,syntax-update-2,add,basic-update,clear,copy,delete,delete-data,delete-insert,delete-where,drop,move,update-silent}` | <https://github.com/w3c/rdf-tests> (`sparql/sparql11`) | `d50a26826f57e04c356d5c30f47fc03125d2a370` (2026-12-21) |
| `sparql12` (all ten directories) | <https://github.com/w3c/rdf-tests> (`sparql/sparql12`) | `d50a26826f57e04c356d5c30f47fc03125d2a370` (2026-12-21) |

`scripts/vendor_w3c_sparql.py` copied the manifests and the files they reference, byte for byte
(`.gitattributes` keeps their line endings). Nothing was changed. The suites for entailment
regimes, federated queries, the protocols and service descriptions were not copied.

## License

The manifests of SPARQL 1.1 state that the tests are "Distributed under both the W3C Test Suite License
and the W3C 3-clause BSD License"; `sparql12/manifest.ttl` names the same two licenses and gives the
second one as `dct:license`. The rdf-tests repository refers to
[Licenses for W3C test suites](https://www.w3.org/copyright/test-suites-licenses/).

The older tests of SPARQL 1.0 are under the W3C Software Notice and License of 31 December 2002. Its full
text is in `sparql10/LICENSE`, as published with the tests.

The two test suite licenses cover mutually exclusive uses. Chronograph uses the tests of 1.1 and 1.2 for
software development under the **W3C 3-clause BSD License**. A subset of a test suite is a
derivative work, so passing these tests is not a claim of conformance to a W3C specification. The
name of W3C and its logos are not used to endorse or promote Chronograph.

Copyright © World Wide Web Consortium (W3C®) and the contributors to the test suites. Files that
carry their own notice keep it unchanged.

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
