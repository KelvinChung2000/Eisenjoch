/// LUT RAM with a port that writes and a port that reads.
module \$lut_ram_simple_dual #(
	parameter ADDRESS = 5, WIDTH = 6,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_W, ADDR_R,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_R
);
	reg [WIDTH-1:0] words [2**ADDRESS-1:0];
	initial words = {>>{CONTENTS}};
	always @(posedge CLK) if (WE) words[ADDR_W] <= WD;
	assign RD_R = words[ADDR_R];
endmodule
