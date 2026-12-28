ENTRY(_start)
SECTIONS {
    . = 0x40200000;
    .text : { *(.text.start) *(.text .text.*) }
    .rodata : ALIGN(16384) { *(.rodata .rodata.*) }
    .data : ALIGN(16384) { *(.data .data.*) }
    .bss : ALIGN(16384) { *(.bss.table) *(.bss .bss.*) }
    /DISCARD/ : { *(.eh_frame*) *(.comment) }
}
