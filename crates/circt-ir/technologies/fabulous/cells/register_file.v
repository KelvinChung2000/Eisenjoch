/// Register file with a port that writes and two ports that read.
module \$register_file (
	input CLK, WE,
	input [4:0] ADDR_W, ADDR_A, ADDR_B,
	input [3:0] WD,
	input A_REG, B_REG,
	output [3:0] RD_A, RD_B
);
	reg [3:0] words [0:31];
	reg [3:0] held_a, held_b;
	always @(posedge CLK) begin
		if (WE) words[ADDR_W] <= WD;
		held_a <= words[ADDR_A];
		held_b <= words[ADDR_B];
	end
	assign RD_A = A_REG ? held_a : words[ADDR_A];
	assign RD_B = B_REG ? held_b : words[ADDR_B];
endmodule
