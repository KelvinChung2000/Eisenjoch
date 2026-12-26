module \$block_ram (
	input CLK, WE, RE,
	input [9:0] ADDR_W, ADDR_R,
	input [15:0] WD,
	output reg [15:0] RD
);
	reg [15:0] words [0:1023];
	always @(posedge CLK) begin
		if (WE) words[ADDR_W] <= WD;
		if (RE) RD <= words[ADDR_R];
	end
endmodule
