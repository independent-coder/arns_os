/* ArnsOS Ring 3 x86_64 ELF64 Linker Script (base 0x00400000, page-isolated W^X segments) */
ENTRY(_start)

SECTIONS
{
    . = 0x0000000000400000;

    .text ALIGN(4K) : {
        *(.text._start)
        *(.text .text.*)
    }

    . = ALIGN(4K);
    .rodata : {
        *(.rodata .rodata.*)
        *(.data.rel.ro .data.rel.ro.*)
    }

    . = ALIGN(4K);
    .data : {
        *(.got .got.*)
        *(.data .data.*)
    }

    . = ALIGN(4K);
    .bss : {
        *(COMMON)
        *(.bss .bss.*)
    }

    /DISCARD/ : {
        *(.eh_frame*)
        *(.comment*)
        *(.note*)
    }
}
