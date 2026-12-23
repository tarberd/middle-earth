{
  mkFlakeModule,
  self,
  ...
}:
mkFlakeModule
  {
    private = [
      ./looking-glass
      ./onehost
      ./uup-converter
    ];
  }
  {
    x86_64-linux = {
      looking-glass = self.looking-glass;
      onehost = self.onehost;
      uup-converter = self.uup-converter;
    };
  }
