# Synthesise a design to the example uarch's cell library (LUT4 + DFF).
#
# Follows nextpnr's own synth_generic.tcl. The example uarch trims nextpnr's IOBs and
# expects an INBUF or OUTBUF on every top-level port, which iopadmap inserts.
#
# Usage: yosys -c synth.tcl -- <src.v> <top> <W> <out.json>

set src   [lindex $argv 0]
set top   [lindex $argv 1]
set width [lindex $argv 2]
set out   [lindex $argv 3]
set LUT_K 4

set here [file dirname [file normalize $argv0]]

yosys read_verilog -lib $here/prims.v
yosys read_verilog $src
yosys chparam -set W $width $top
yosys hierarchy -check -top $top
yosys proc
yosys flatten
yosys tribuf -logic
yosys deminout
yosys synth -run coarse
yosys memory_map
yosys opt -full
yosys techmap -map +/techmap.v
yosys opt -fast
yosys dfflegalize -cell {$_DFF_P_} 0
yosys abc -lut $LUT_K -dress
yosys clean
yosys techmap -D LUT_K=$LUT_K -map $here/cells_map.v
yosys iopadmap -bits -inpad INBUF O:PAD -outpad OUTBUF I:PAD \
    -ignore INBUF PAD -ignore OUTBUF PAD
yosys clean
yosys hierarchy -check
yosys stat
yosys write_json $out
