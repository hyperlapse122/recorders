/* The replacement ROM body. It fills the low ROM window with branches at reset. */
ENTRY(reset)
SECTIONS
{
  .vectors 0x00800000 : { KEEP(*(.vectors)) }
  .text : { *(.text .text.*) }
  .rodata : { *(.rodata .rodata.*) *(.data.rel.ro .data.rel.ro.*) }
  .ARM.exidx : { *(.ARM.exidx*) }
  /* Own state lives past the code, outside the chip RAM that the application lays out. */
  .bss 0x00810000 (NOLOAD) : { state_start = .; *(.data .data.* .bss .bss.* COMMON) . = ALIGN(4); state_end = .; }
  /DISCARD/ : { *(.ARM.attributes) *(.comment) }
}
