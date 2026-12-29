# W3C JSON-LD test suite (vendored subset)

`json-ld-api` holds an unmodified subset of the tests of
<https://github.com/w3c/json-ld-api>, commit `fd4f7eb41f679fb73a54923143c473c3a1d06093`
(2026-11-18). `scripts/vendor_w3c_jsonld.py` copies the `toRdf`, `fromRdf` and `compact` manifests,
their inputs and expected outputs, context documents and the original license notice.
They are test data, not compiled into Chronograph or included in a wheel.

Copyright © World Wide Web Consortium (W3C®) and the contributors to the JSON-LD Test Suite.
As stated in `json-ld-api/LICENSE.md`, the tests are dual licensed under the W3C Test Suite
License and the W3C 3-clause BSD License (see
<https://www.w3.org/copyright/test-suites-licenses/>). We use the subset for software
development under the W3C 3-clause BSD License. This is not a claim of conformance.

## W3C 3-clause BSD License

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
