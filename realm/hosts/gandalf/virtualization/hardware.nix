{
  mkFlakeModule,
  ...
}:
mkFlakeModule { } {
  firmware = {
    ovmfCode = "/run/libvirt/nix-ovmf/edk2-x86_64-code.fd";
    ovmfSecureCode = "/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd";
    nvramTemplate = "/run/libvirt/nix-ovmf/edk2-i386-vars.fd";
    nvramDir = "/var/lib/libvirt/qemu/nvram";
  };
  gpu = {
    pciDomain = "0x0000";
    pciBus = "0x07";
    pciSlot = "0x00";
    sysfsAddress = "0000:07:00.0";
    lspciFilter = "07:00";
  };
}
