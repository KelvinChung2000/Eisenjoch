/// LUT RAM with a port that reads and writes, and three ports that read.
module \$lut_ram_quad #(
	parameter ADDRESS = 5, WIDTH = 2,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A, ADDR_B, ADDR_C, ADDR_D,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A, RD_B, RD_C, RD_D
);
	reg [WIDTH-1:0] words [2**ADDRESS-1:0];
	initial words = {>>{CONTENTS}};
	always @(posedge CLK) if (WE) words[ADDR_A] <= WD;
	assign RD_A = words[ADDR_A];
	assign RD_B = words[ADDR_B];
	assign RD_C = words[ADDR_C];
	assign RD_D = words[ADDR_D];
endmodule
