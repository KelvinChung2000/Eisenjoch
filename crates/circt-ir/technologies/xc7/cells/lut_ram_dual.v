/// LUT RAM with a port that reads and writes, and a port that reads.
module \$lut_ram_dual #(parameter ADDRESS = 5, WIDTH = 4) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A, ADDR_B,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A, RD_B
);
	reg [WIDTH-1:0] words [0:2**ADDRESS-1];
	always @(posedge CLK) if (WE) words[ADDR_A] <= WD;
	assign RD_A = words[ADDR_A];
	assign RD_B = words[ADDR_B];
endmodule
