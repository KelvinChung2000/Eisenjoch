/// LUT RAM with one port that reads and writes.
module \$lut_ram_single #(
	parameter ADDRESS = 5, WIDTH = 8,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A
);
	reg [WIDTH-1:0] words [2**ADDRESS-1:0];
	initial words = {>>{CONTENTS}};
	always @(posedge CLK) if (WE) words[ADDR_A] <= WD;
	assign RD_A = words[ADDR_A];
endmodule
