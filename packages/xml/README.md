# xml

Well-formed subset: elements, attributes, text, predefined entities. Writer: `element`, `escape`. Reader helpers: `root_name`, `text_of`, `attr_of`, `unescape`. Limits: no namespaces, DTD, CDATA, comments processing, or tree DOM; `text_of` returns direct text of the first matching element.
