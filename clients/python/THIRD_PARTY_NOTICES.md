# Third-party notices for Python Office export

This inventory records the optional Office dependencies installed for WP6
verification. Each dependency is installed separately and carries its own
license and notices. The [shared client notices](../THIRD_PARTY_NOTICES.md)
cover the generated repository inventory.

| Distribution | Version inspected | License |
|---|---|---|
| [python-docx](https://pypi.org/project/python-docx/1.2.0/) | 1.2.0 | MIT |
| [openpyxl](https://pypi.org/project/openpyxl/3.1.5/) | 3.1.5 | MIT |
| [python-pptx](https://pypi.org/project/python-pptx/1.0.2/) | 1.0.2 | MIT |
| [lxml](https://pypi.org/project/lxml/6.2.1/) | 6.2.1 | BSD-3-Clause. See its wheel's `LICENSES.txt` for included components and exceptions. |
| [Pillow](https://pypi.org/project/Pillow/13.0.0/) | 13.0.0 | MIT-CMU. Native libraries vary by wheel and build. |
| [XlsxWriter](https://pypi.org/project/XlsxWriter/3.3.5/) | 3.3.5 | BSD-2-Clause |
| [et-xmlfile](https://pypi.org/project/et-xmlfile/2.0.0/) | 2.0.0 | MIT. Its `LICENCE.python` also covers code reused from the Python standard library. |
| [typing-extensions](https://pypi.org/project/typing-extensions/4.16.0/) | 4.16.0 | PSF-2.0 |

The lxml wheel notices list zlib under the Zlib license, libiconv under
LGPL 2.1, and libxml2, libxslt and libexslt under MIT. They also identify
embedded code under other terms, including PSF-2.0. Pillow builds can include
image codecs and other native libraries. Consult the upstream license files for
the selected wheel or platform build.
