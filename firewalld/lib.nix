{ lib }:

{
  toXmlAttrs = lib.mapAttrs' (name: lib.nameValuePair ("@" + name));
  mkXmlAttr = name: value: { "@${name}" = value; };
  filterNullAttrs = lib.filterAttrsRecursive (_: value: value != null);
}
